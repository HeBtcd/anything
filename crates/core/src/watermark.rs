use serde::{Deserialize, Serialize};
use std::fmt;

/// Precise point up to which an answer is valid: (volume, journal generation, usn).
/// journal_id distinguishes journal generations: when the journal is deleted and
/// recreated the id changes and all prior usn positions are meaningless.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Watermark {
    pub volume_guid: [u8; 16],
    pub journal_id: u64,
    pub usn: i64,
}

impl fmt::Display for Watermark {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}/{:x}/{:x}",
            GuidFmt(self.volume_guid),
            self.journal_id,
            self.usn
        )
    }
}

struct GuidFmt([u8; 16]);
impl fmt::Display for GuidFmt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let g = &self.0;
        // GUID text form uses mixed endianness per the first three fields.
        write!(
            f,
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            g[3], g[2], g[1], g[0], g[5], g[4], g[7], g[6],
            g[8], g[9], g[10], g[11], g[12], g[13], g[14], g[15]
        )
    }
}

impl Watermark {
    pub fn parse(s: &str) -> Option<Watermark> {
        let mut parts = s.split('/');
        let guid_s = parts.next()?;
        let journal_id = u64::from_str_radix(parts.next()?, 16).ok()?;
        let usn = i64::from_str_radix(parts.next()?, 16).ok()?;
        if parts.next().is_some() {
            return None;
        }
        let hex: String = guid_s.chars().filter(|c| *c != '-').collect();
        if hex.len() != 32 {
            return None;
        }
        let raw: Vec<u8> = (0..16)
            .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok())
            .collect::<Option<_>>()?;
        // undo the text-form endianness of the first three fields
        let mut g = [0u8; 16];
        g[0] = raw[3];
        g[1] = raw[2];
        g[2] = raw[1];
        g[3] = raw[0];
        g[4] = raw[5];
        g[5] = raw[4];
        g[6] = raw[7];
        g[7] = raw[6];
        g[8..].copy_from_slice(&raw[8..]);
        Some(Watermark {
            volume_guid: g,
            journal_id,
            usn,
        })
    }
}

/// Index health, always surfaced in machine output. Never silently degrade.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    /// Cold scan complete, journal tailing, no gaps.
    Ready,
    /// Cold scan or journal catch-up in progress; answers may be partial.
    Resyncing,
    /// Journal wrapped past our position (ERROR_JOURNAL_ENTRY_DELETED) or the
    /// journal id changed; index state is undefined until rescan completes.
    JournalWrapped,
    /// Volume offline, access lost, or an invariant violation was detected.
    Degraded,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watermark_roundtrip() {
        let w = Watermark {
            volume_guid: [
                0x67, 0x45, 0x23, 0x01, 0xef, 0xcd, 0xab, 0x89, 1, 2, 3, 4, 5, 6, 7, 8,
            ],
            journal_id: 0x0123456789abcdef,
            usn: 0x1a2b3c,
        };
        let s = w.to_string();
        let back = Watermark::parse(&s).expect("parse");
        assert_eq!(back, w);
    }

    #[test]
    fn parse_rejects_garbage() {
        assert!(Watermark::parse("").is_none());
        assert!(Watermark::parse("x/y/z").is_none());
        assert!(Watermark::parse("01234567-89ab-cdef-0102-030405060708/ff/10/extra").is_none());
    }
}
