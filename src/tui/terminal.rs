//! Claude Code itself, from here: the `/` menu, commands, and the terminal a session runs in.
use super::*;
use crate::chat::{ACCENT, DIM, FAINT, RAISED};
use crate::claude::{self, Cmd};
use crate::rex::{self, Pane, Submit};
use ratatui::widgets::{Block, BorderType, Clear};

/// A session's terminal, being watched or shown.
pub struct Peek {
    pane: Pane,
    sid: String,
    lines: Vec<Line<'static>>,
    pub shown: bool,
    /// It is asking something: close when that is over.
    asking: bool,
    /// Its message box is there, and for how many looks in a row that did not change.
    free: bool,
    same: u32,
    /// Typed, not sent yet: one process per word is enough.
    typed: String,
    next: i64,
    until: i64,
}

impl Peek {
    fn new(pane: Pane, sid: String, shown: bool, now: i64) -> Peek {
        Peek {
            pane,
            sid,
            lines: vec![],
            shown,
            asking: false,
            free: true,
            same: 0,
            typed: String::new(),
            next: 0,
            until: now + 4_000,
        }
    }

    fn flush(&mut self) {
        if !self.typed.is_empty() {
            self.pane.text(&std::mem::take(&mut self.typed));
        }
        self.next = 0;
    }
}

/// Rex's name for a key that is not just text.
fn key_name(k: &KeyEvent) -> Option<String> {
    let name = match k.code {
        KeyCode::Char(' ') => "space".into(),
        KeyCode::Char(c) => c.to_string(),
        KeyCode::Enter => "enter".into(),
        KeyCode::Esc => "escape".into(),
        KeyCode::Tab | KeyCode::BackTab => "tab".into(),
        KeyCode::Backspace => "backspace".into(),
        KeyCode::Delete => "delete".into(),
        KeyCode::Up => "up".into(),
        KeyCode::Down => "down".into(),
        KeyCode::Left => "left".into(),
        KeyCode::Right => "right".into(),
        KeyCode::Home => "home".into(),
        KeyCode::End => "end".into(),
        KeyCode::PageUp => "pageup".into(),
        KeyCode::PageDown => "pagedown".into(),
        KeyCode::F(n) => format!("f{n}"),
        _ => return None,
    };
    let mut out = String::new();
    for (m, s) in [
        (KeyModifiers::CONTROL, "ctrl+"),
        (KeyModifiers::ALT, "alt+"),
        (KeyModifiers::SHIFT, "shift+"),
    ] {
        if k.modifiers.contains(m) || (s == "shift+" && k.code == KeyCode::BackTab) {
            out.push_str(s);
        }
    }
    Some(out + &name)
}

impl App {
    pub(super) fn pane(&self, sid: &str) -> Option<Pane> {
        let id = live::rex_pane(self.registry.as_ref()?, sid)?;
        let bin = self.rex.clone();
        Some(Pane { bin, id })
    }

    /// Type into the session's terminal, as if you did. False if that was not possible.
    pub(super) fn type_there(&mut self, sid: &str, text: &str) -> bool {
        let command = claude::is_command(text);
        let Some(pane) = self.pane(sid) else {
            if command {
                self.say("not sent: commands need a session that runs in Rex");
            }
            return false;
        };
        let r = pane.submit(text);
        if command {
            match r {
                Submit::Done => {}
                Submit::Draft => {
                    self.say("not sent: there is an unsent message in its terminal (^t shows it)")
                }
                Submit::Busy => self.say("not sent: answer this first"),
                Submit::Gone => self.say("not sent: its terminal does not answer"),
            }
            if matches!(r, Submit::Done | Submit::Busy) {
                let shown = r == Submit::Busy;
                self.peek = Some(Peek::new(pane, sid.into(), shown, self.now));
            }
        }
        r == Submit::Done
    }

    /// Show the terminal of the session at hand.
    pub(super) fn show_terminal(&mut self) {
        let key = self.open.as_ref().or(self.selected.as_ref());
        let key = key.or(self.rows.first().map(|r| &r.key));
        let Some(sid) = key.and_then(|k| k.split('/').next()).map(String::from) else {
            return;
        };
        match self.pane(&sid) {
            Some(p) => {
                self.peek = Some(Peek::new(p, sid, true, self.now));
                self.look(self.now);
            }
            None => self.say("cannot tell which terminal this session is in (works in Rex)"),
        }
    }

    pub fn terminal_shown(&self) -> bool {
        self.peek.as_ref().is_some_and(|p| p.shown)
    }

    /// Send what was typed, and see what its terminal shows now.
    pub fn look(&mut self, now: i64) {
        let Some(p) = &mut self.peek else { return };
        if !p.typed.is_empty() {
            p.flush();
        }
        if now < p.next {
            return;
        }
        p.next = now + 150;
        let ended = self.procs.get(&p.sid).is_some_and(|x| !x.alive);
        let Some(lines) = p.pane.screen().filter(|_| !ended) else {
            if p.shown {
                self.say("its terminal does not answer any more");
            }
            self.peek = None;
            return;
        };
        let free = rex::prompt(&lines).is_some();
        p.lines = lines;
        p.same = if free == p.free { p.same + 1 } else { 1 };
        p.free = free;
        // one look can fall in the middle of a redraw
        if p.same < 2 {
            return;
        }
        if !free {
            p.shown = true;
            p.asking = true;
        } else if p.asking || (!p.shown && now > p.until) {
            self.peek = None;
        }
    }

    pub(super) fn terminal_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        // ctrl-c twice would quit Claude Code: that takes going there
        if ctrl && matches!(k.code, KeyCode::Char('q' | 'c')) {
            return self.leave_terminal();
        }
        let Some(p) = &mut self.peek else { return };
        match (k.code, key_name(&k)) {
            (KeyCode::Char(c), _) if !ctrl && !alt => p.typed.push(c),
            (_, Some(name)) => {
                p.flush();
                p.pane.key(&name);
            }
            _ => {}
        }
    }

    pub(super) fn terminal_paste(&mut self, s: &str) {
        if let Some(p) = &mut self.peek {
            p.flush();
            p.pane.paste(s);
        }
    }

    pub(super) fn leave_terminal(&mut self) {
        if let Some(mut p) = self.peek.take() {
            p.flush();
        }
    }

    // ── the menu ─────────────────────────────────────────────────────────────────────────

    /// Commands for what is being typed, best first.
    pub fn menu(&self) -> Vec<&Cmd> {
        let typed = || {
            let (s, a) = self.target()?;
            let d = &self.drafts.get(self.open.as_ref()?)?.text;
            let t = d.strip_prefix('/')?;
            let on = self.focus == Focus::Chat && !self.menu_off && a.kind == Kind::Master;
            (on && !t.contains(char::is_whitespace)).then_some((s, t))
        };
        let Some((s, t)) = typed() else {
            return vec![];
        };
        claude::find(self.commands.get(&s.cwd).unwrap_or(&self.known), t)
    }

    /// The draft changed. A new `/` asks Claude Code for its commands again, so that the menu
    /// follows its updates and new skills; until it answers, the last list has to do.
    pub(super) fn edited(&mut self) {
        self.menu_at = 0;
        self.menu_off = false;
        let draft = self.open.as_ref().and_then(|k| self.drafts.get(k));
        if draft.is_none_or(|d| !d.text.starts_with('/')) {
            self.menu_asked = false;
            return;
        }
        let cwd = self.target().map(|(s, _)| s.cwd.clone());
        if let (Some(cwd), Some(bin), false) = (cwd, self.claude.clone(), self.menu_asked) {
            self.menu_asked = true;
            let keep = self.db.with_file_name("commands.md");
            let tx = self.news.0.clone();
            std::thread::spawn(move || {
                let list = claude::ask_commands(&bin, &cwd, &keep);
                let _ = tx.send(News::Commands(cwd, list));
            });
        }
    }

    /// True if the key was for the menu.
    pub(super) fn menu_key(&mut self, k: KeyEvent) -> bool {
        let n = self.menu().len();
        if n == 0 {
            return false;
        }
        let plain = !k
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT);
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Down => self.menu_at = (self.menu_at + 1) % n,
            KeyCode::Char('n') if ctrl => self.menu_at = (self.menu_at + 1) % n,
            KeyCode::Up => self.menu_at = (self.menu_at + n - 1) % n,
            KeyCode::Char('p') if ctrl => self.menu_at = (self.menu_at + n - 1) % n,
            KeyCode::Tab => self.take_command(self.menu_at, " "),
            KeyCode::Enter if plain => {
                self.take_command(self.menu_at, "");
                return false; // and send it
            }
            KeyCode::Esc => self.menu_off = true,
            _ => return false,
        }
        true
    }

    pub(super) fn take_command(&mut self, i: usize, end: &str) {
        let Some(name) = self.menu().get(i).map(|c| c.name.clone()) else {
            return;
        };
        if let Some(d) = self.open.clone().and_then(|k| self.drafts.get_mut(&k)) {
            d.text = format!("/{name}{end}");
            d.at = d.len();
        }
    }
}

// ── drawing ──────────────────────────────────────────────────────────────────────────────

/// The menu, on top of the conversation and right above the message box.
pub(super) fn draw_menu(f: &mut Frame, app: &mut App, input: Rect, top: u16) {
    let all = app.menu();
    let room = input.y.saturating_sub(top).saturating_sub(2);
    let rows = all.len().min(10).min(room as usize);
    if rows == 0 || input.width < 12 {
        return;
    }
    let at = app.menu_at.min(all.len() - 1);
    let from = (at + 1).saturating_sub(rows);
    let area = Rect::new(
        input.x,
        input.y - rows as u16 - 2,
        input.width,
        rows as u16 + 2,
    );
    let w = area.width as usize - 2;
    let view = &all[from..from + rows];
    let name_w = view.iter().map(|c| c.name.chars().count() + 3).max();
    let name_w = name_w.unwrap_or(0).min(w / 2);
    let lines: Vec<Line> = view
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let on = from + i == at;
            let name = cut(Line::raw(format!(" /{}", c.name)), name_w).to_string();
            let mut l = vec![Span::styled(
                format!("{name:name_w$}"),
                if on { bold(ACCENT) } else { fg(ACCENT) },
            )];
            if !c.hint.is_empty() {
                let hint = cut(Line::raw(c.hint.clone()), 24);
                l.push(Span::styled(format!("{hint} "), fg(FAINT)));
            }
            l.push(Span::styled(
                c.about.clone(),
                if on { Style::new() } else { dim() },
            ));
            let l = cut(l.into(), w);
            if on {
                l.style(RAISED)
            } else {
                l
            }
        })
        .collect();
    let title = format!(" {} of {} · tab completes · enter runs ", at + 1, all.len());
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(fg(FAINT))
        .title_bottom(Line::styled(title, fg(DIM)).right_aligned());
    let inner = block.inner(area);
    f.render_widget(Clear, area);
    f.render_widget(block, area);
    for (i, l) in lines.into_iter().enumerate() {
        let r = row_of(inner, i as u16);
        f.render_widget(l, r);
        app.hits.push((r, Hit::Command(from + i)));
    }
}

pub(super) fn draw_terminal(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(p) = &app.peek else { return };
    let name = app.sessions.iter().find(|s| s.id == p.sid);
    let name = name.map_or_else(|| short(&p.sid), session_name);
    let left = vec![
        Span::styled(format!(" {name}'s terminal"), bold(scolor(&p.sid))),
        Span::styled("  what you type goes to Claude Code", dim()),
    ];
    let back = " ^q back to agentdash ";
    let head = row_of(area, 0);
    let w = area.width as usize;
    let l = ends(left.into(), Line::styled(back, RAISED), w);
    text(f, vec![l], head);
    text(
        f,
        vec![Line::styled("─".repeat(w), fg(FAINT))],
        row_of(area, 1),
    );
    let x = head.right().saturating_sub(back.len() as u16);
    app.hits.push((
        Rect {
            x,
            width: back.len() as u16,
            ..head
        }
        .intersection(head),
        Hit::Back,
    ));

    // the end of it is where things happen
    let blank = |l: &&Line| l.to_string().trim().is_empty();
    let n = p.lines.len() - p.lines.iter().rev().take_while(blank).count();
    let body = Rect::new(
        area.x,
        area.y + 2,
        area.width,
        area.height.saturating_sub(2),
    );
    let body = body.intersection(area);
    let from = n.saturating_sub(body.height as usize);
    for (i, l) in p.lines[from..n].iter().enumerate() {
        f.render_widget(l, row_of(body, i as u16));
    }
}
