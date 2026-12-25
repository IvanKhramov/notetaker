//! Shared vocabulary for ASR correction and summary prompts.
use std::{fs, io, path::Path};

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct VocabularyPreset {
    pub id: &'static str,
    pub title: &'static str,
    #[serde(skip)]
    entries: &'static str,
}

pub fn builtin_presets() -> &'static [VocabularyPreset] {
    &[
        VocabularyPreset {
            id: "it-devops",
            title: "IT и DevOps",
            entries: "Kubernetes = кубернетес, кубернетис
CI/CD = си ай си ди, сиай сиди
gRPC = джи ар пи си
PostgreSQL = постгрес, постгрескьюэль
Docker = докер
GitLab = гитлаб
Terraform = терраформ
Prometheus = прометеус
Grafana = графана",
        },
        VocabularyPreset {
            id: "product-analytics",
            title: "Продуктовая аналитика",
            entries: "A/B = эй би
DAU = ди эй ю
MAU = эм эй ю
Retention = ретеншн
LTV = эл ти ви
ARPU = арпу
Яндекс Метрика = яндекс метрика",
        },
        VocabularyPreset {
            id: "ru-vcs",
            title: "Российские ВКС",
            entries: "Контур.Толк = контур толк
Яндекс Телемост = яндекс телемост
TrueConf = труконф
МТС Линк = мтс линк
152-ФЗ = сто пятьдесят второй федеральный закон, 152 фз",
        },
    ]
}

/// Conservative inverse text normalization. Require separate words and an
/// explicit unit or full date. Preserve whitespace outside matched phrases.
pub fn normalize_russian_itn(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut code = false;
    for part in text.split_inclusive('`') {
        if code {
            out.push_str(part);
        } else {
            let mut rest = part;
            while !rest.is_empty() {
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                let word = &rest[..end];
                if let Some((normalized, consumed)) = normalize_number(rest, word) {
                    out.push_str(&normalized);
                    rest = &rest[consumed..];
                } else {
                    out.push_str(word);
                    rest = &rest[end..];
                }
                let trimmed = rest.trim_start();
                out.push_str(&rest[..rest.len() - trimmed.len()]);
                rest = trimmed;
            }
        }
        if part.ends_with('`') {
            code = !code;
        }
    }
    out
}

fn normalize_number(text: &str, number: &str) -> Option<(String, usize)> {
    fn digits(s: &str) -> bool {
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
    }
    fn word(s: &str) -> &str {
        s.trim_end_matches(['.', ',', ';', ':', '!', '?'])
    }
    if !digits(number)
        && !number
            .split_once(',')
            .is_some_and(|(a, b)| digits(a) && digits(b))
    {
        return None;
    }
    let mut words = text.lines().next()?.split(' ').skip(1);
    let next = words.next()?;
    let suffix = word(next);
    if matches!(suffix, "процент" | "процента" | "процентов") {
        return Some((format!("{number}%"), number.len() + 1 + suffix.len()));
    }
    let third = words.next()?;
    let fourth = word(words.next()?);
    if next == "на" && digits(third) && matches!(fourth, "мм" | "см" | "м" | "км") {
        return Some((
            format!("{number}×{third}"),
            number.len() + next.len() + third.len() + 2,
        ));
    }
    let month = [
        "января",
        "февраля",
        "марта",
        "апреля",
        "мая",
        "июня",
        "июля",
        "августа",
        "сентября",
        "октября",
        "ноября",
        "декабря",
    ]
    .iter()
    .position(|m| *m == next)?
        + 1;
    if fourth != "года" || third.len() != 4 || !digits(third) {
        return None;
    }
    chrono::NaiveDate::from_ymd_opt(third.parse().ok()?, month as u32, number.parse().ok()?)?;
    let len = number.len() + next.len() + third.len() + fourth.len() + 3;
    Some((
        format!("{number} {next} {third} г."),
        len + usize::from(text[len..].starts_with('.')),
    ))
}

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
        Self::load_for_folder(global, library, None, &[])
    }

    /// The folder is the final selection resolved by Library::inherit_folder.
    pub fn load_for_folder(
        global: &str,
        library: &Path,
        folder: Option<&str>,
        presets: &[String],
    ) -> io::Result<Self> {
        let mut vocabulary = Self::parse(global);
        for id in presets {
            if let Some(preset) = builtin_presets().iter().find(|p| p.id == id) {
                vocabulary.merge(preset.entries);
            }
        }
        match fs::read_to_string(library.join(".notetaker/vocabulary.txt")) {
            Ok(text) => vocabulary.merge(&text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        if let Some(folder) = folder.filter(|name| !name.is_empty()) {
            let lib = crate::Library::open(library).map_err(io::Error::other)?;
            let folders = lib.load_folders().map_err(io::Error::other)?;
            if let Some(settings) = folders.value.get(folder) {
                vocabulary.merge(&settings.vocabulary);
            }
        }
        Ok(vocabulary)
    }

    /// Preserve comments and existing aliases. Revision checking prevents lost edits.
    pub fn add_term_to_library(
        library: &Path,
        term: &str,
        alias: Option<&str>,
    ) -> crate::Result<()> {
        let term = term.trim();
        let alias = alias.map(str::trim).filter(|s| !s.is_empty());
        if term.contains(['\r', '\n', '='])
            || Self::parse(term).terms() != [term]
            || alias.is_some_and(|s| s.contains(['\r', '\n', ',', '=']))
        {
            return Err(
                io::Error::new(io::ErrorKind::InvalidInput, "Некорректная запись словаря").into(),
            );
        }
        let lib = crate::Library::open(library)?;
        let mut file = lib.load_shared_text("vocabulary.txt")?;
        let parsed = Self::parse(&file.value);
        let mut aliases = Vec::new();
        if let Some(entry) = parsed
            .entries
            .iter()
            .find(|e| e.lower == term.to_lowercase())
        {
            if alias.is_none_or(|s| entry.aliases.contains(&s.to_lowercase())) && entry.term == term
            {
                return Ok(());
            }
            aliases.clone_from(&entry.aliases);
        }
        if let Some(alias) = alias
            && !aliases.contains(&alias.to_lowercase())
        {
            aliases.push(alias.into());
        }
        if !file.value.is_empty() && !file.value.ends_with('\n') {
            file.value.push('\n');
        }
        file.value.push_str(term);
        if !aliases.is_empty() {
            file.value.push_str(" = ");
            file.value.push_str(&aliases.join(", "));
        }
        file.value.push('\n');
        lib.save_shared_text("vocabulary.txt", &file.value, file.revision)?;
        Ok(())
    }

    /// Read global terms and enabled presets from the app's shared config.
    pub fn load(library: &Path) -> io::Result<Self> {
        let settings = crate::app_config::AppSettings::load()?;
        Self::load_for_folder(
            &settings.vocabulary,
            library,
            None,
            &settings.vocabulary_presets,
        )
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

#[cfg(test)]
mod integration_tests {
    use super::*;

    #[test]
    fn folder_wins_over_library_presets_and_global() {
        let dir = tempfile::tempdir().unwrap();
        let library = crate::Library::open(dir.path()).unwrap();
        let mut folders = library.load_folders().unwrap();
        folders.value.insert(
            "Team/A".into(),
            crate::folders::FolderSettings {
                vocabulary: "Kubernetes = кластер".into(),
                ..Default::default()
            },
        );
        library
            .save_folders(&folders.value, folders.revision)
            .unwrap();
        let presets = builtin_presets()
            .iter()
            .map(|p| p.id.to_owned())
            .collect::<Vec<_>>();
        let load = |folder| {
            Vocabulary::load_for_folder(
                "Kubernetes = глобальный\nFlant",
                dir.path(),
                folder,
                &presets,
            )
            .unwrap()
        };
        assert!(
            Vocabulary::with_library("", dir.path())
                .unwrap()
                .terms()
                .is_empty()
        );
        assert_eq!(
            load(None).correct("кубернетес контур толк арпу"),
            "Kubernetes Контур.Толк ARPU"
        );
        Vocabulary::add_term_to_library(dir.path(), "Kubernetes", Some("библиотека")).unwrap();
        assert_eq!(load(Some("Team")).correct("библиотека"), "Kubernetes");
        let v = load(Some("Team/A"));
        assert_eq!(v.correct("кластер библиотека"), "Kubernetes библиотека");
        assert!(v.terms().contains(&"Flant".into()));
    }

    #[test]
    fn confirmed_alias_preserves_file_and_rejects_injection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".notetaker/vocabulary.txt");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "# comment\nFlant = флант").unwrap();
        let add = |alias| Vocabulary::add_term_to_library(dir.path(), "Flant", Some(alias));
        add("флэнт").unwrap();
        let once = fs::read_to_string(&path).unwrap();
        assert!(once.starts_with("# comment\nFlant = флант\n"));
        add("ФЛЭНТ").unwrap();
        assert!(add("one\nOther = two").is_err());
        assert!(Vocabulary::add_term_to_library(dir.path(), "bad=term", None).is_err());
        assert_eq!(once, fs::read_to_string(path).unwrap());
        assert_eq!(
            Vocabulary::parse(&once).correct("флант флэнт"),
            "Flant Flant"
        );
    }

    #[test]
    fn normalizes_only_unambiguous_russian_phrases() {
        assert_eq!(
            normalize_russian_itn(
                "20 на 20 см, 12 марта 2014 года.\n  5,5 процентов! 1 процент 2 процента"
            ),
            "20×20 см, 12 марта 2014 г.\n  5,5%! 1% 2%"
        );
        let untouched =
            "x_20 на 20 см 20 на 20 см2 v2.1 5 процентов_роста 31 февраля 2024 года `20 на 20 см`";
        assert_eq!(normalize_russian_itn(untouched), untouched);
    }
}
