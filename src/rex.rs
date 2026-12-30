//! The terminal a session runs in, through the Rex CLI: look at it and type into it.
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

pub struct Pane {
    pub bin: PathBuf,
    /// `block:<uuid>`
    pub id: String,
}

#[derive(Debug, PartialEq)]
pub enum Submit {
    Done,
    /// Somebody's half-typed message is in the box.
    Draft,
    /// No message box on screen: it shows a question, a picker, or no Claude Code at all.
    Busy,
    Gone,
}

/// Rows from the end that can be on screen. A terminal can have a very long scrollback.
const TAIL: usize = 300;

impl Pane {
    fn rex(&self, args: &[&str], input: &str) -> Option<Vec<u8>> {
        let mut p = Command::new(&self.bin)
            .args(["--timeout", "2s", args[0], "-b", &self.id])
            .args(&args[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        // not on the command line: that is visible to every process
        let _ = p.stdin.take()?.write_all(input.as_bytes());
        let o = p.wait_with_output().ok()?;
        o.status.success().then_some(o.stdout)
    }

    pub fn screen(&self) -> Option<Vec<Line<'static>>> {
        Some(parse(&self.rex(&["capture", "--format", "vt"], "")?))
    }

    pub fn text(&self, s: &str) -> bool {
        self.rex(&["send"], s).is_some()
    }

    /// Like text pasted by hand: it cannot press keys or open a menu.
    pub fn paste(&self, s: &str) -> bool {
        self.text(&format!("\x1b[200~{}\x1b[201~", harmless(s)))
    }

    pub fn key(&self, name: &str) -> bool {
        self.rex(&["send-key", name], "").is_some()
    }

    pub fn focus(&self) -> bool {
        self.rex(&["focus"], "").is_some()
    }

    /// Type a message or a command into Claude Code and press enter, if its box is free.
    pub fn submit(&self, text: &str) -> Submit {
        let now = |s: &Pane| s.screen().map(|l| prompt(&l));
        match now(self) {
            None => return Submit::Gone,
            Some(None) => return Submit::Busy,
            Some(Some(d)) if !d.is_empty() => return Submit::Draft,
            _ => {}
        }
        let text = harmless(text);
        let sent = if text.contains(['\n', '@']) {
            self.paste(&text)
        } else {
            self.text(&text)
        };
        if !sent {
            return Submit::Gone;
        }
        // enter right behind the text would count as part of it: wait until it is there
        let squeeze = |s: &str| s.split_whitespace().collect::<String>();
        let mut seen = String::new();
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(40));
            seen = squeeze(&now(self).flatten().unwrap_or_default());
            if seen == squeeze(&text) {
                break;
            }
        }
        if !seen.is_empty() && self.key("enter") {
            Submit::Done
        } else {
            Submit::Gone
        }
    }
}

fn harmless(s: &str) -> String {
    let ok = |c: &char| *c == '\n' || !c.is_control();
    s.chars().filter(ok).collect()
}

/// What is in Claude Code's message box: Some("") when it is free, None when there is no box.
/// The box is `❯` at the left edge between two rules. A suggestion in it is dim.
pub fn prompt(screen: &[Line]) -> Option<String> {
    let rule = |l: &Line| l.to_string().starts_with("───");
    let top = |i: &usize| rule(&screen[i - 1]) && screen[*i].to_string().starts_with(['❯', '!']);
    let i = (1..screen.len()).rev().find(top)?;
    let n = screen[i..].iter().position(rule)?;
    let mut out = String::new();
    for l in &screen[i..i + n] {
        let typed = |s: &&Span| {
            !s.style
                .add_modifier
                .intersects(Modifier::DIM | Modifier::REVERSED)
        };
        out.extend(l.spans.iter().filter(typed).map(|s| s.content.as_ref()));
        out.push('\n');
    }
    Some(out.trim_start_matches(['❯', '!']).trim().to_string())
}

/// Text with styles, as `rex capture --format vt` prints it: colors, and jumps over blanks.
pub fn parse(vt: &[u8]) -> Vec<Line<'static>> {
    let s = String::from_utf8_lossy(vt);
    let all = s.lines().count();
    let mut st = Style::new();
    s.lines()
        .skip(all.saturating_sub(TAIL))
        .map(|l| line(l, &mut st))
        .collect()
}

fn line(l: &str, st: &mut Style) -> Line<'static> {
    let mut spans = vec![];
    let mut run = String::new();
    let mut it = l.chars();
    while let Some(c) = it.next() {
        if c != '\x1b' {
            if !c.is_control() {
                run.push(c);
            }
            continue;
        }
        if !run.is_empty() {
            spans.push(Span::styled(std::mem::take(&mut run), *st));
        }
        match it.next() {
            Some('[') => {
                let mut args = String::new();
                match it.by_ref().find(|c| {
                    let last = ('@'..='~').contains(c);
                    if !last {
                        args.push(*c);
                    }
                    last
                }) {
                    Some('m') => style(st, &args),
                    Some('C') => {
                        let n = args.parse::<usize>().unwrap_or(1).min(1_000);
                        spans.push(Span::raw(" ".repeat(n)));
                    }
                    _ => {}
                }
            }
            // a link or a title: up to BEL or ESC \
            Some(']' | 'P' | '_' | '^') => {
                while let Some(c) = it.next() {
                    if c == '\x07' || (c == '\x1b' && it.next().is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    if !run.is_empty() {
        spans.push(Span::styled(run, *st));
    }
    Line::from(spans)
}

/// Select graphic rendition.
fn style(st: &mut Style, args: &str) {
    let mut it = args.split(';');
    while let Some(x) = it.next() {
        // `4:3`, `38:2::1:2:3`: details of one code, in one piece
        let mut parts = x.split(':').filter(|p| !p.is_empty());
        let Ok(n) = parts.next().unwrap_or("0").parse::<u8>() else {
            continue;
        };
        let mut rest: Vec<u8> = parts.filter_map(|p| p.parse().ok()).collect();
        let on = |m| st.add_modifier(m);
        match n {
            0 => *st = Style::new(),
            1 => *st = on(Modifier::BOLD),
            2 => *st = on(Modifier::DIM),
            3 => *st = on(Modifier::ITALIC),
            4 if rest.first() == Some(&0) => st.add_modifier.remove(Modifier::UNDERLINED),
            4 => *st = on(Modifier::UNDERLINED),
            7 => *st = on(Modifier::REVERSED),
            9 => *st = on(Modifier::CROSSED_OUT),
            22 => st.add_modifier.remove(Modifier::BOLD | Modifier::DIM),
            23 => st.add_modifier.remove(Modifier::ITALIC),
            24 => st.add_modifier.remove(Modifier::UNDERLINED),
            27 => st.add_modifier.remove(Modifier::REVERSED),
            29 => st.add_modifier.remove(Modifier::CROSSED_OUT),
            30..=37 => st.fg = Some(Color::Indexed(n - 30)),
            40..=47 => st.bg = Some(Color::Indexed(n - 40)),
            90..=97 => st.fg = Some(Color::Indexed(n - 82)),
            100..=107 => st.bg = Some(Color::Indexed(n - 92)),
            39 => st.fg = None,
            49 => st.bg = None,
            38 | 48 | 58 => {
                if rest.is_empty() {
                    let kind = it.next().and_then(|k| k.parse().ok()).unwrap_or(0);
                    let count = if kind == 2 { 3 } else { 1 };
                    rest.push(kind);
                    rest.extend(it.by_ref().take(count).filter_map(|p| p.parse::<u8>().ok()));
                }
                let c = match rest[..] {
                    [5, i] => Some(Color::Indexed(i)),
                    [2, .., r, g, b] => Some(Color::Rgb(r, g, b)),
                    _ => None,
                };
                match n {
                    38 => st.fg = c,
                    48 => st.bg = c,
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_contents() {
        let l = parse(b"\x1b[0m\x1b[1;38;2;1;2;3mab\x1b[2Cc\x1b[0md\r\n\x1b[38:2::4:5:6;48;5;7mx\x1b[39;49my\r\n");
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].to_string(), "ab  cd");
        assert_eq!(l[0].spans[0].style.fg, Some(Color::Rgb(1, 2, 3)));
        assert_eq!(l[0].spans[0].style.add_modifier, Modifier::BOLD);
        assert_eq!(l[0].spans[1].style, Style::new());
        assert_eq!(l[0].spans[3].style, Style::new());
        assert_eq!(l[1].spans[0].style.fg, Some(Color::Rgb(4, 5, 6)));
        assert_eq!(l[1].spans[0].style.bg, Some(Color::Indexed(7)));
        assert_eq!(
            (l[1].spans[1].style.fg, l[1].spans[1].style.bg),
            (None, None)
        );
        let l = parse("\x1b]8;;http://x\x1b\\link\x1b]8;;\x07 日本\x07".as_bytes());
        assert_eq!(l[0].to_string(), "link 日本");
        let junk: Vec<u8> = (0..=255u8).cycle().take(5_000).collect();
        parse(&junk);
        for cut in [
            "\x1b",
            "\x1b[",
            "\x1b[38;2;1",
            "\x1b[38m",
            "\x1b]8;;",
            "\x1b[999999999999C",
        ] {
            parse(cut.as_bytes());
        }
        let long = "x\n".repeat(5_000);
        assert_eq!(parse(long.as_bytes()).len(), TAIL);
    }

    #[test]
    fn prompt_or_not() {
        let p = |s: &str| prompt(&parse(s.as_bytes()));
        let rule = "\x1b[38;2;136;136;136m──────\x1b[0m";
        let boxed = |s: &str| {
            p(&format!(
                "❯ old\n\n{rule}\r\n{s}\r\n{rule}\r\n  auto mode\r\n"
            ))
        };
        assert_eq!(boxed("❯\u{a0}").as_deref(), Some(""));
        assert_eq!(
            boxed("❯\u{a0}\x1b[2mTry \"fix\"\x1b[0m").as_deref(),
            Some("")
        );
        // the cursor sits on the first letter of the suggestion
        assert_eq!(
            boxed("❯\u{a0}\x1b[7mT\x1b[0;2mry\x1b[0m").as_deref(),
            Some("")
        );
        assert_eq!(boxed("❯\u{a0}half\x1b[1Ca").as_deref(), Some("half a"));
        assert_eq!(boxed("❯\u{a0}\n  second").as_deref(), Some("second"));
        assert_eq!(boxed("! ls").as_deref(), Some("ls"));
        assert_eq!(p("▔▔▔▔\n   Select model\n   ❯ 1. Haiku\n"), None);
        assert_eq!(p(&format!("{rule}\n Bash command\n ❯ 1. Yes\n")), None);
        assert_eq!(p("~/code ❯ \n"), None);
        assert_eq!(p("❯ said before\n"), None);
        assert_eq!(p(""), None);
    }
}
