//! Shared vocabulary for ASR correction and summary prompts.
use std::{fs, io, path::Path};

#[derive(Clone, Debug, Default)]
pub struct Vocabulary {
    entries: Vec<Entry>,
}

#[derive(Clone, Debug)]
struct Entry {
    term: String,
    lower: String,
    aliases: Vec<String>,
}

impl Vocabulary {
    pub fn parse(text: &str) -> Self {
        let mut vocabulary = Self::default();
        vocabulary.merge(text);
        vocabulary
    }

    /// Library entries override global entries with the same canonical spelling.
    pub fn with_library(global: &str, library: &Path) -> io::Result<Self> {
        let mut vocabulary = Self::parse(global);
        match fs::read_to_string(library.join(".notetaker/vocabulary.txt")) {
            Ok(text) => vocabulary.merge(&text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        Ok(vocabulary)
    }

    /// Read only the optional vocabulary field from the app's shared config.
    pub fn load(library: &Path) -> io::Result<Self> {
        let global = crate::app_config::AppSettings::load()?.vocabulary;
        Self::with_library(&global, library)
    }

    pub fn merge(&mut self, text: &str) {
        for line in text
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
        {
            let (term, aliases) = line.split_once('=').unwrap_or((line, ""));
            let term = term.trim();
            if !term.chars().any(char::is_alphanumeric)
                || !term.chars().all(|c| {
                    c.is_alphanumeric()
                        || c.is_whitespace()
                        || matches!(c, '-' | '.' | '+' | '#' | '/' | '_')
                })
            {
                continue;
            }
            let lower = term.to_lowercase();
            self.entries.retain(|entry| entry.lower != lower);
            self.entries.push(Entry {
                term: term.into(),
                lower,
                aliases: aliases
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_lowercase)
                    .collect(),
            });
        }
    }

    pub fn terms(&self) -> Vec<String> {
        self.entries
            .iter()
            .map(|entry| entry.term.clone())
            .collect()
    }

    pub fn hotwords(&self) -> Vec<String> {
        self.entries
            .iter()
            .flat_map(|Entry { term, aliases, .. }| {
                std::iter::once(term.clone()).chain(aliases.iter().cloned())
            })
            .filter(|term| {
                term.chars()
                    .all(|c| c.is_alphanumeric() || c == ' ' || c == '-')
            })
            .collect()
    }

    pub fn prompt_context(&self) -> String {
        if self.entries.is_empty() {
            return String::new();
        }
        format!(
            "\n\nПравильное написание терминов: {}",
            self.entries
                .iter()
                .map(|Entry { term, aliases, .. }| {
                    if aliases.is_empty() {
                        term.clone()
                    } else {
                        format!("{term} ({})", aliases.join(", "))
                    }
                })
                .collect::<Vec<_>>()
                .join("; ")
        )
    }

    pub fn correct(&self, text: &str) -> String {
        if self.entries.is_empty() {
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while !rest.is_empty() {
            let first = rest.chars().next().expect("nonempty");
            if first.is_alphanumeric() || first == '.' {
                // Longest explicit phrase wins. Later library entries win ties.
                let mut best = None;
                for entry in &self.entries {
                    for spelling in std::iter::once(&entry.lower).chain(&entry.aliases) {
                        if let Some(len) = match_phrase(rest, spelling)
                            && best.is_none_or(|(n, _)| len >= n)
                        {
                            best = Some((len, &entry.term));
                        }
                    }
                }
                if let Some((len, term)) = best {
                    out.push_str(term);
                    rest = &rest[len..];
                    continue;
                }
            }
            if !first.is_alphanumeric() {
                out.push(first);
                rest = &rest[first.len_utf8()..];
                continue;
            }
            let end = rest
                .find(|c: char| !c.is_alphanumeric())
                .unwrap_or(rest.len());
            let word = &rest[..end];
            let lower = word.to_lowercase();
            let mut replacement = word;
            if lower.chars().count() >= 5 {
                let mut candidates = self.entries.iter().filter(|entry| {
                    let target = &entry.lower;
                    target.chars().count() >= 5
                        && same_script(&lower, target)
                        && edit_one(&lower, target)
                });
                if let Some(entry) = candidates.next()
                    && candidates.next().is_none()
                {
                    replacement = &entry.term;
                }
            }
            out.push_str(replacement);
            rest = &rest[end..];
        }
        out
    }
}

fn match_phrase(text: &str, spelling: &str) -> Option<usize> {
    let mut rest = text;
    let mut words = spelling.split_whitespace();
    let mut word = words.next()?;
    loop {
        let raw = rest.get(..word.len())?;
        if !raw.eq_ignore_ascii_case(word) && raw.to_lowercase() != word {
            return None;
        }
        rest = &rest[word.len()..];
        let Some(next) = words.next() else { break };
        if !rest.starts_with([' ', '\t']) {
            return None;
        }
        rest = rest.trim_start_matches([' ', '\t']);
        word = next;
    }
    (!rest.starts_with(char::is_alphanumeric)).then_some(text.len() - rest.len())
}

fn same_script(a: &str, b: &str) -> bool {
    let latin = |s: &str| s.chars().all(|c| c.is_ascii_alphabetic());
    let cyrillic = |s: &str| s.chars().all(|c| ('а'..='я').contains(&c) || c == 'ё');
    (latin(a) && latin(b)) || (cyrillic(a) && cyrillic(b))
}

fn edit_one(a: &str, b: &str) -> bool {
    // An extra final case vowel is not a typo ("Фланта", "Кластеру").
    if !b.is_ascii()
        && a.strip_prefix(b)
            .is_some_and(|ending| ending.chars().count() == 1 && "аеиоуыэюяё".contains(ending))
    {
        return false;
    }
    let a: Vec<_> = a.chars().collect();
    let b: Vec<_> = b.chars().collect();
    if a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let (mut i, mut j, mut edits) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            i += 1;
            j += 1;
            continue;
        }
        edits += 1;
        if edits > 1 {
            return false;
        }
        if a.len() >= b.len() {
            i += 1;
        }
        if b.len() >= a.len() {
            j += 1;
        }
    }
    edits + (a.len() - i) + (b.len() - j) <= 1
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn conservative_unicode_correction_and_aliases() {
        let vocabulary =
            Vocabulary::parse("Deckhouse\nKubernetes\nFlant\nwerf = верф, вёрф\nfesco\nИкрамов");
        assert_eq!(
            vocabulary.correct("deckhous, Kubernetees! ВЁРФ и верф; Икрамовв."),
            "Deckhouse, Kubernetes! werf и werf; Икрамов."
        );
        assert_eq!(
            vocabulary.correct("декхаус флант верфы Flan fast fesco123"),
            "декхаус флант верфы Flan fast fesco123"
        );
        assert_eq!(Vocabulary::parse("house\nmouse").correct("louse"), "louse");
        assert_eq!(Vocabulary::parse("werf").correct("вёрф"), "вёрф");
    }
    #[test]
    fn preserves_declensions_and_matches_whole_phrases_and_technical_terms() {
        let v = Vocabulary::parse(
            "Флант\nКластер\nC++\nC#\n.NET\nNode.js\nCI/CD\nk8s_prod\nNew\nNew York = нью йорк\nGit-Lab = гит-лаб",
        );
        assert_eq!(
            v.correct("Фланта Кластеру, c++ c# .net node.JS ci/cd K8S_PROD."),
            "Фланта Кластеру, C++ C# .NET Node.js CI/CD k8s_prod."
        );
        assert_eq!(
            v.correct("new  york, Нью Йорк! гит-лаб git-lab; new yorker"),
            "New York, New York! Git-Lab Git-Lab; New yorker"
        );
    }
    #[test]
    fn library_overrides_global_and_keeps_other_terms() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(".notetaker")).unwrap();
        fs::write(
            dir.path().join(".notetaker/vocabulary.txt"),
            "WERF = вёрф\nKubernetes",
        )
        .unwrap();
        let vocabulary = Vocabulary::with_library("werf = верф\nFlant", dir.path()).unwrap();
        assert_eq!(vocabulary.correct("верф вёрф flant"), "верф WERF Flant");
        assert_eq!(vocabulary.terms(), ["Flant", "WERF", "Kubernetes"]);
        assert!(
            vocabulary
                .prompt_context()
                .contains("Правильное написание терминов:")
        );
    }
}
