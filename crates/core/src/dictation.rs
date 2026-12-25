//! Private, opt-in dictation data. Never create a meeting for a dictation.
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DictationSnippet {
    pub trigger: String,
    #[serde(alias = "text")]
    pub replacement: String,
    #[serde(default)]
    pub case_sensitive: bool,
}

fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn contact(value: &str) -> bool {
    let s = value.trim();
    s.contains('@')
        || s.contains("://")
        || s.starts_with("www.")
        || (s.contains('.') && !s.contains(char::is_whitespace) && !s.ends_with('.'))
        || (s.chars().filter(char::is_ascii_digit).count() >= 5
            && s.chars()
                .all(|c| c.is_ascii_digit() || "+()- .".contains(c)))
}

/// Prefer the longest trigger. Never expand text inserted by another snippet.
pub fn apply_snippets(text: &str, snippets: &[DictationSnippet]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let previous = text[..text.len() - rest.len()].chars().next_back();
        let hit = snippets
            .iter()
            .filter_map(|s| {
                let trigger = s.trigger.trim();
                if trigger.is_empty() || (word(first) && previous.is_some_and(word)) {
                    return None;
                }
                let len = rest
                    .char_indices()
                    .nth(trigger.chars().count())
                    .map_or(rest.len(), |(i, _)| i);
                let (candidate, tail) = rest.split_at(len);
                if candidate.ends_with(word) && tail.starts_with(word) {
                    return None;
                }
                (candidate == trigger
                    || (!s.case_sensitive && candidate.to_lowercase() == trigger.to_lowercase()))
                .then_some((len, &s.replacement))
            })
            .max_by_key(|(len, _)| *len);
        if let Some((len, value)) = hit {
            out.push_str(value);
            rest = &rest[len..];
            if let Some(tail) = rest.strip_prefix('.')
                && !tail.starts_with('.')
                && (contact(value) || value.ends_with('.'))
            {
                rest = tail;
            }
        } else {
            out.push(first);
            rest = &rest[first.len_utf8()..];
        }
    }
    out
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DictationFormatting {
    pub append_space: bool,
    pub strip_trailing_period: bool,
    pub lowercase_start: bool,
}

pub fn format_dictation(text: &str, f: &DictationFormatting) -> String {
    let mut s = text.trim();
    if f.strip_trailing_period && !s.ends_with("..") {
        s = s.strip_suffix('.').unwrap_or(s).trim_end();
    }
    let Some(first) = s.chars().next() else {
        return String::new();
    };
    let mut out = if f.lowercase_start {
        format!("{}{}", first.to_lowercase(), &s[first.len_utf8()..])
    } else {
        s.to_owned()
    };
    if f.append_space {
        out.push(' ');
    }
    out
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DictationEntry {
    pub timestamp: DateTime<Utc>,
    pub text: String,
    pub cancelled: bool,
}

#[derive(Default, Debug, Serialize, Deserialize)]
pub struct DictationHistory {
    pub entries: Vec<DictationEntry>,
}

impl DictationHistory {
    fn prune(&mut self) {
        let cutoff = Utc::now() - TimeDelta::days(14);
        self.entries.retain(|e| e.timestamp >= cutoff);
        self.entries.drain(..self.entries.len().saturating_sub(200));
    }
    pub fn load(dir: &Path) -> io::Result<Self> {
        Self::update(dir, None)
    }
    pub fn record(dir: &Path, text: String, cancelled: bool) -> io::Result<Self> {
        Self::update(
            dir,
            Some(DictationEntry {
                timestamp: Utc::now(),
                text,
                cancelled,
            }),
        )
    }
    fn update(dir: &Path, entry: Option<DictationEntry>) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let lock = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("dictation-history.lock"))?;
        lock.lock()?;
        let path = dir.join("dictation-history.json");
        let mut history: Self = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e),
        };
        let len = history.entries.len();
        let changed = entry.is_some();
        history.entries.extend(entry);
        history.prune();
        if changed || len != history.entries.len() {
            let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
            serde_json::to_writer(&mut tmp, &history)?;
            tmp.as_file().sync_all()?;
            tmp.persist(path)?;
        }
        Ok(history)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn boundaries_and_contacts() {
        let snippets = [
            ("почта", "me@example.org"),
            ("мой сайт", "https://example.org"),
            ("телефон", "+7 (999) 123-4567"),
            ("мой", "my"),
        ]
        .map(|(trigger, replacement)| DictationSnippet {
            trigger: trigger.into(),
            replacement: replacement.into(),
            case_sensitive: false,
        });
        assert_eq!(
            apply_snippets(
                "«Почта», почтамт, эПочта, МОЙ САЙТ. телефон. почта.",
                &snippets
            ),
            "«me@example.org», почтамт, эПочта, https://example.org +7 (999) 123-4567 me@example.org"
        );
        assert_eq!(
            apply_snippets(
                "Мой мой_1 мой",
                &[DictationSnippet {
                    case_sensitive: true,
                    ..snippets[3].clone()
                }]
            ),
            "Мой мой_1 my"
        );
    }
    #[test]
    fn formatting() {
        let f = DictationFormatting {
            append_space: true,
            strip_trailing_period: true,
            lowercase_start: true,
        };
        assert_eq!(format_dictation(" Привет. ", &f), "привет ");
        assert_eq!(format_dictation("А...", &f), "а... ");
        assert_eq!(format_dictation("", &f), "");
    }
    #[test]
    fn cancelled_retained_and_old_entries_removed() {
        let dir = tempfile::tempdir().unwrap();
        let mut history = DictationHistory::default();
        for i in 0..202 {
            history.entries.push(DictationEntry {
                timestamp: Utc::now(),
                text: i.to_string(),
                cancelled: false,
            });
        }
        history.entries[201].timestamp -= TimeDelta::days(15);
        fs::write(
            dir.path().join("dictation-history.json"),
            serde_json::to_vec(&history).unwrap(),
        )
        .unwrap();
        DictationHistory::record(dir.path(), "recover".into(), true).unwrap();
        let saved = DictationHistory::load(dir.path()).unwrap();
        assert_eq!(saved.entries.len(), 200);
        assert_eq!(saved.entries[0].text, "2");
        assert_eq!(saved.entries[198].text, "200");
        assert!(saved.entries[199].cancelled);
    }
}
