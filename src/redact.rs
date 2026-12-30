//! Redaction and clipping. Everything that reaches the DB passes through here first.
//!
//! Accepted false positives (documented in README): `max_tokens=4096` style keys that
//! contain "token", 13-19 digit numbers starting 2-6 that happen to pass Luhn, 12-digit
//! numbers that pass Verhoeff, uppercase IBAN-shaped ids. Accepted false negatives:
//! bare bank account numbers with no "a/c"/"account" keyword nearby, 40-char hex secrets
//! (indistinguishable from git SHAs).
use regex::{Captures, Regex};
use std::sync::OnceLock;

// Each rule compiles on first use only, behind a cheap literal prefilter in `redact`:
// the hook runs once per process, so compiling all rules up front costs ~5 ms per event.
macro_rules! rule {
    ($name:ident, $pat:expr) => {
        fn $name() -> &'static Regex {
            static R: OnceLock<Regex> = OnceLock::new();
            R.get_or_init(|| Regex::new($pat).expect("static regex"))
        }
    };
}
rule!(
    privkey,
    r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(-----END [A-Z ]*PRIVATE KEY-----|$)"
);
rule!(
    jwt,
    r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}"
);
rule!(
    bearer,
    r"(?i)\b(bearer|basic|token)\s+[A-Za-z0-9._~+/=-]{12,}"
);
rule!(
    prefixed,
    r"\b(sk-[A-Za-z0-9_-]{16,}|(sk|pk|rk)_(live|test)_[A-Za-z0-9]{10,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|xox[abpors]-[A-Za-z0-9-]{10,}|AKIA[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{35}|rzp_(live|test)_[A-Za-z0-9]{10,}|glpat-[A-Za-z0-9_-]{16,})"
);
rule!(
    flag,
    r"(?i)(--?(?:api[_-]?key|token|password|passwd|secret|auth|key)[\s=]+)(\S{4,})"
);
rule!(
    kv,
    r#"(?i)\b([A-Za-z0-9_.-]*(?:api[_-]?key|secret|token|passw(?:or)?d|pwd|credential|private[_-]?key|access[_-]?key|authorization)[A-Za-z0-9_.-]*)(\s*["']?\s*[:=]\s*["']?)([^\s"',;&]{4,})"#
);
rule!(userinfo, r"(?i)\b([a-z][a-z0-9+.-]*://[^/\s:@]+):[^/\s@]+@");
rule!(vpa, r"\b([A-Za-z0-9._-]{2,})@([A-Za-z]{2,})\b");
rule!(pan, r"\b[A-Z]{3}[PCHFATBLJG][A-Z][0-9]{4}[A-Z]\b");
rule!(card, r"\b[2-6](?:[ -]?\d){12,18}\b");
rule!(aadhaar, r"\b[2-9]\d{3}[ -]?\d{4}[ -]?\d{4}\b");
rule!(
    bank,
    r"(?i)\b(a/c|acc(?:ount)?|acct)(\s*(?:no\.?|number|num|#)?\s*[:=#-]?\s*)(\d{9,18})\b"
);
rule!(iban, r"\b[A-Z]{2}\d{2}[A-Z0-9]{11,30}\b");

/// Common UPI handles. `ok*`, `pt*` and `wa*` prefixes cover the PSP families.
const UPI: &[&str] = &[
    "upi",
    "ybl",
    "ibl",
    "axl",
    "apl",
    "yapl",
    "paytm",
    "icici",
    "sbi",
    "hdfcbank",
    "axisbank",
    "axisb",
    "kotak",
    "kmbl",
    "idfcbank",
    "idfcfirst",
    "yesbank",
    "yespay",
    "freecharge",
    "airtel",
    "jio",
    "ikwik",
    "fbl",
    "federal",
    "indus",
    "pnb",
    "boi",
    "barodampay",
    "aubank",
    "rbl",
    "citi",
    "hsbc",
    "scb",
    "dbs",
    "unionbank",
    "cnrb",
    "mahb",
    "jupiteraxis",
    "fam",
    "slice",
    "postbank",
    "abfspay",
    "timecosmos",
    "pingpay",
    "naviaxis",
    "superyes",
];

fn is_upi(h: &str) -> bool {
    let h = h.to_ascii_lowercase();
    UPI.contains(&h.as_str())
        || (h.len() > 4 && (h.starts_with("ok") || h.starts_with("pt") || h.starts_with("wa")))
}

pub fn luhn(digits: &[u8]) -> bool {
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &d)| {
            let d = d as u32;
            if i % 2 == 1 {
                let x = d * 2;
                if x > 9 {
                    x - 9
                } else {
                    x
                }
            } else {
                d
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

const VD: [[u8; 10]; 10] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9],
    [1, 2, 3, 4, 0, 6, 7, 8, 9, 5],
    [2, 3, 4, 0, 1, 7, 8, 9, 5, 6],
    [3, 4, 0, 1, 2, 8, 9, 5, 6, 7],
    [4, 0, 1, 2, 3, 9, 5, 6, 7, 8],
    [5, 9, 8, 7, 6, 0, 4, 3, 2, 1],
    [6, 5, 9, 8, 7, 1, 0, 4, 3, 2],
    [7, 6, 5, 9, 8, 2, 1, 0, 4, 3],
    [8, 7, 6, 5, 9, 3, 2, 1, 0, 4],
    [9, 8, 7, 6, 5, 4, 3, 2, 1, 0],
];
const VP: [[u8; 10]; 8] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9],
    [1, 5, 7, 6, 2, 8, 3, 0, 9, 4],
    [5, 8, 0, 3, 7, 9, 6, 1, 4, 2],
    [8, 9, 1, 6, 0, 4, 3, 5, 2, 7],
    [9, 4, 5, 3, 1, 2, 6, 8, 7, 0],
    [4, 2, 8, 6, 5, 7, 3, 9, 0, 1],
    [2, 7, 9, 3, 8, 0, 6, 4, 1, 5],
    [7, 0, 4, 6, 9, 1, 3, 2, 5, 8],
];

/// Verhoeff checksum (used by Aadhaar).
pub fn verhoeff(digits: &[u8]) -> bool {
    let mut c = 0usize;
    for (i, &d) in digits.iter().rev().enumerate() {
        c = VD[c][VP[i % 8][d as usize] as usize] as usize;
    }
    c == 0
}

fn digits(s: &str) -> Vec<u8> {
    s.bytes()
        .filter(u8::is_ascii_digit)
        .map(|b| b - b'0')
        .collect()
}

/// Redact secrets, credentials and personal identifiers. Cheap no-op for empty input.
pub fn redact(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    // Prefilters: a rule only runs (and compiles) if its necessary literals are present.
    let lower = s.to_ascii_lowercase();
    let has = |k: &str| lower.contains(k);
    let nd = s.bytes().filter(u8::is_ascii_digit).count();
    let upper = s.bytes().any(|b| b.is_ascii_uppercase());
    let kw = [
        "key",
        "token",
        "passw",
        "pwd",
        "secret",
        "auth",
        "credential",
    ]
    .iter()
    .any(|k| has(k));
    let mut s = s.to_string();
    let mut sub = |on: bool, re: fn() -> &'static Regex, with: &str| {
        if on {
            s = re().replace_all(&s, with).into_owned();
        }
    };
    sub(lower.contains("private key"), privkey, "<REDACTED:privkey>");
    sub(lower.contains("eyj"), jwt, "<REDACTED:jwt>");
    sub(
        has("bearer") || has("basic") || has("token"),
        bearer,
        "$1 <REDACTED>",
    );
    sub(
        [
            "sk-",
            "sk_",
            "pk_",
            "rk_",
            "gh",
            "github_pat_",
            "xox",
            "akia",
            "aiza",
            "rzp_",
            "glpat-",
        ]
        .iter()
        .any(|k| has(k)),
        prefixed,
        "<REDACTED:key>",
    );
    sub(has("://") && has("@"), userinfo, "$1:<REDACTED>@");
    sub(kw && has("-"), flag, "${1}<REDACTED>");
    if kw && (has("=") || has(":")) {
        s = kv()
            .replace_all(&s, |c: &Captures| {
                if c[3].starts_with("<REDACTED") {
                    c[0].to_string()
                } else {
                    format!("{}{}<REDACTED>", &c[1], &c[2])
                }
            })
            .into_owned();
    }
    if nd >= 12 {
        s = card()
            .replace_all(&s, |c: &Captures| {
                let d = digits(&c[0]);
                if (13..=19).contains(&d.len()) && luhn(&d) {
                    "<REDACTED:card>".to_string()
                } else {
                    c[0].to_string()
                }
            })
            .into_owned();
        s = aadhaar()
            .replace_all(&s, |c: &Captures| {
                if verhoeff(&digits(&c[0])) {
                    "<REDACTED:aadhaar>".to_string()
                } else {
                    c[0].to_string()
                }
            })
            .into_owned();
    }
    let mut sub = |on: bool, re: fn() -> &'static Regex, with: &str| {
        if on {
            s = re().replace_all(&s, with).into_owned();
        }
    };
    sub(
        nd >= 9 && (has("a/c") || has("acc")),
        bank,
        "$1$2<REDACTED:acct>",
    );
    sub(nd >= 2 && upper, iban, "<REDACTED:iban>");
    sub(nd >= 4 && upper, pan, "<REDACTED:pan>");
    if !s.contains('@') {
        return s;
    }
    // VPA: only known UPI handles, and not an email (handle followed by '.').
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    for c in vpa().captures_iter(&s) {
        let m = c.get(0).expect("match");
        if !s[m.end()..].starts_with('.') && is_upi(&c[2]) {
            out.push_str(&s[last..m.start()]);
            out.push_str("<REDACTED:vpa>");
            last = m.end();
        }
    }
    out.push_str(&s[last..]);
    out
}

/// Collapse whitespace and clip to `n` chars (char-safe), adding an ellipsis if cut.
pub fn clip(s: &str, n: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= n {
        flat
    } else {
        let mut t: String = flat.chars().take(n.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

/// Redact first, then clip, so a clip never cuts a secret into an unrecognisable prefix.
pub fn safe(s: &str, n: usize) -> String {
    clip(&redact(s), n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aadhaar_like(prefix: &str) -> String {
        (0..10)
            .map(|d| format!("{prefix}{d}"))
            .find(|s| verhoeff(&digits(s)))
            .unwrap()
    }

    #[test]
    fn secrets() {
        let cases = [
            (
                "curl -H 'Authorization: Bearer abcdefghijklmnop123'",
                "abcdefghijklmnop123",
            ),
            (
                "export ANTHROPIC_API_KEY=sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAA",
                "sk-ant",
            ),
            ("stripe sk_live_51HxxxxxxxxxxxxXYZ", "sk_live_51H"),
            (
                "git clone https://ghp_abcdefghijklmnopqrstuvwxyz0123@github.com/x",
                "ghp_abc",
            ),
            ("aws AKIAIOSFODNN7EXAMPLE", "AKIAIOSFODNN7EXAMPLE"),
            ("password: hunter22", "hunter22"),
            ("{\"client_secret\": \"s3cr3tvalue\"}", "s3cr3tvalue"),
            ("mysql --password supersecret -u root", "supersecret"),
            ("postgres://admin:pa55word@db.local/x", "pa55word"),
            (
                "jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N",
                "eyJhbGci",
            ),
            ("rzp_live_ABCDEFGHIJ1234", "rzp_live"),
        ];
        for (input, secret) in cases {
            let out = redact(input);
            assert!(!out.contains(secret), "{input} -> {out}");
            assert!(out.contains("<REDACTED"), "{input} -> {out}");
        }
    }

    #[test]
    fn personal_data() {
        assert_eq!(
            redact("card 4111 1111 1111 1111 ok"),
            "card <REDACTED:card> ok"
        );
        assert_eq!(redact("4111-1111-1111-1111"), "<REDACTED:card>");
        assert_eq!(
            redact("pay to rahul.k@okaxis now"),
            "pay to <REDACTED:vpa> now"
        );
        assert_eq!(redact("vpa 9876543210@ybl"), "vpa <REDACTED:vpa>");
        assert_eq!(redact("PAN ABCPE1234F"), "PAN <REDACTED:pan>");
        assert_eq!(redact("a/c no: 123456789012"), "a/c no: <REDACTED:acct>");
        assert_eq!(redact("account 00112233445566"), "account <REDACTED:acct>");
        assert_eq!(
            redact("IBAN GB82WEST12345698765432"),
            "IBAN <REDACTED:iban>"
        );
        let a = aadhaar_like("23456789012");
        assert_eq!(redact(&format!("uid {a}")), "uid <REDACTED:aadhaar>");
    }

    #[test]
    fn leaves_ordinary_text_alone() {
        for s in [
            "cargo test --workspace",
            "wc -l /private/tmp/agentdash-probe/a.txt",
            "4111111111111112", // fails Luhn
            "ts 1796280869225", // epoch ms starts with 1: not a card candidate
            "git@github.com:org/repo.git",
            "mail me at dev@example.com",
            "npm i react@latest",
            "sha 3f2c1b4d5e6f7a8091a2b3c4d5e6f7a8091a2b3c",
            "",
        ] {
            assert_eq!(redact(s), s);
        }
    }

    #[test]
    fn accepted_false_positive() {
        // Documented: key names containing "token" are redacted even when harmless.
        assert_eq!(redact("max_tokens=4096"), "max_tokens=<REDACTED>");
    }

    #[test]
    fn clip_is_char_safe() {
        assert_eq!(clip("héllo  wörld", 5), "héll…");
        assert_eq!(clip("a\n b", 10), "a b");
        assert_eq!(
            safe("token=abcdef1234567890 and more text", 12),
            "token=<REDA…"
        );
    }
}
