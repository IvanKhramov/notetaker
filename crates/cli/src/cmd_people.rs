use anyhow::Result;
use notetaker_core::{DigestFilter, DigestPeriod, Library};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct PeopleArgs {
    #[arg(long)]
    json: bool,
    #[arg(long)]
    library: Option<PathBuf>,
    #[arg(long)]
    folder: Option<String>,
}
#[derive(clap::Args)]
pub struct PersonArgs {
    pub person: String,
    #[arg(long)]
    library: Option<PathBuf>,
    #[arg(long)]
    folder: Option<String>,
}
#[derive(clap::Args)]
pub struct DigestArgs {
    #[arg(long, required_unless_present = "start", conflicts_with_all = ["start", "end"])]
    week: bool,
    #[arg(long, requires = "week")]
    prev: bool,
    /// First local calendar date (YYYY-MM-DD), inclusive.
    #[arg(long, requires = "end")]
    start: Option<chrono::NaiveDate>,
    /// First excluded local calendar date (YYYY-MM-DD).
    #[arg(long, requires = "start")]
    end: Option<chrono::NaiveDate>,
    #[arg(long)]
    person: Option<String>,
    #[arg(long)]
    series: Option<String>,
    #[arg(long)]
    no_llm: bool,
    #[arg(long)]
    json: bool,
    #[arg(long)]
    library: Option<PathBuf>,
    #[arg(long)]
    folder: Option<String>,
}
type Preferences = notetaker_core::app_config::AppSettings;
fn library(path: Option<PathBuf>) -> Result<(Library, Preferences)> {
    let prefs = Preferences::load()?;
    let root = path.unwrap_or_else(|| prefs.library.clone());
    Ok((Library::open(root)?, prefs))
}
pub fn people(args: PeopleArgs) -> Result<()> {
    let (library, prefs) = library(args.library)?;
    let people: Vec<_> = library
        .people_in_folder(
            false,
            &prefs.user_name,
            &prefs.user_aliases,
            args.folder.as_deref(),
        )?
        .into_iter()
        .filter(|p| !p.hidden)
        .collect();
    if args.json {
        println!("{}", serde_json::to_string(&people)?);
        return Ok(());
    }
    for person in people {
        println!(
            "{} <{}>",
            person.name,
            person.emails.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
    Ok(())
}
pub fn person(args: PersonArgs) -> Result<()> {
    let (library, prefs) = library(args.library)?;
    let page = library.person_page_in_folder(
        resolve_person(&library, &prefs, args.folder.as_deref(), &args.person)?,
        false,
        args.folder.as_deref(),
    )?;
    println!("{}", serde_json::to_string_pretty(&page)?);
    Ok(())
}
fn resolve_person(
    library: &Library,
    prefs: &Preferences,
    folder: Option<&str>,
    name: &str,
) -> Result<notetaker_core::Person> {
    let matches: Vec<_> = library
        .people_in_folder(false, &prefs.user_name, &prefs.user_aliases, folder)?
        .into_iter()
        .filter(|p| p.id == name || p.matches(name))
        .collect();
    anyhow::ensure!(
        matches.len() == 1,
        "Человек не найден или имя неоднозначно; укажите email"
    );
    Ok(matches.into_iter().next().unwrap())
}
pub fn digest(args: DigestArgs) -> Result<()> {
    let cancel = crate::cancellation()?;
    let (library, prefs) = library(args.library)?;
    let period = match (args.start, args.end) {
        (Some(start), Some(end)) => DigestPeriod { start, end },
        _ => DigestPeriod::week(chrono::Local::now(), args.prev),
    };
    let person = args
        .person
        .as_deref()
        .map(|name| resolve_person(&library, &prefs, args.folder.as_deref(), name))
        .transpose()?;
    let digest = library.digest(
        period,
        &DigestFilter {
            folder: args.folder,
            person,
            series_id: args.series.clone(),
        },
        &chrono::Local,
        false,
    )?;
    let digest = if args.no_llm {
        digest
    } else {
        notetaker_llm::summarize_digest(digest, crate::optional_config().as_ref(), cancel.clone())
    };
    anyhow::ensure!(!cancel.is_cancelled(), "digest cancelled");
    // The on-disk name only distinguishes dates and folder. Never replace a
    // complete digest with a person/series subset.
    if args.person.is_none() && args.series.is_none() {
        let path = library.save_digest(&digest)?;
        if !args.json {
            println!(
                "{}\n\n{}",
                digest.markdown,
                notetaker_core::display_path(path)
            );
        }
    } else if !args.json {
        println!("{}", digest.markdown);
    }
    if args.json {
        println!("{}", serde_json::to_string(&digest)?);
    }
    Ok(())
}
