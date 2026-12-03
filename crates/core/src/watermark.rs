use serde::{Deserialize, Serialize};
use std::fmt;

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
        write!(
            f,
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            g[0], g[1], g[2], g[3], g[4], g[5], g[6], g[7],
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
        let mut g = [0u8; 16];
        g.copy_from_slice(&raw);
        Some(Watermark {
            volume_guid: g,
            journal_id,
            usn,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    Ready,
    Resyncing,
    JournalWrapped,
    Degraded,
}
