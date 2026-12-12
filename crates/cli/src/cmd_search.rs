use anyhow::Result;
use clap::Parser;
use notetaker_core::{Anchor, SearchFilter, SearchMode};

#[derive(Parser)]
pub struct SearchArgs {
    pub query: String,
    #[arg(long)]
    json: bool,
    #[arg(long)]
    pub folder: Option<String>,
    #[arg(long, default_value = "hybrid")]
    pub mode: SearchMode,
    #[arg(long)]
    pub library: Option<std::path::PathBuf>,
    #[arg(long, default_value_t = 10)]
    pub limit: usize,
}
#[derive(Parser)]
pub struct ReindexArgs {
    #[arg(long)]
    pub semantic: bool,
    #[arg(long)]
    pub library: Option<std::path::PathBuf>,
}
pub fn anchor(value: Option<&Anchor>) -> String {
    match value {
        Some(Anchor::Notes { line }) => format!("notes.md:{line}"),
        Some(Anchor::Summary { line }) => format!("enhanced.md:{line}"),
        Some(Anchor::Transcript { start_ms, .. }) => crate::cmd_record::timestamp(*start_ms),
        None => String::new(),
    }
}

pub fn search(args: SearchArgs) -> Result<()> {
    let library = crate::open_library(args.library)?;
    let config = crate::optional_config();
    // The synchronous query API has no cancellation token.
    ctrlc::set_handler(|| {
        notetaker_runtime::process::terminate_all();
        std::process::exit(130);
    })?;
    let result = notetaker_llm::search::search(
        &library,
        &args.query,
        args.limit.min(100),
        args.mode,
        &SearchFilter {
            folder: args.folder,
            ..Default::default()
        },
        config.as_ref(),
        true,
    )?;
    if let Some(note) = result.note {
        eprintln!("{note}");
    }
    if args.json {
        let hits: Vec<_> = result
            .hits
            .iter()
            .map(|hit| {
                serde_json::json!({
                    "meeting_id": hit.meeting_id, "title": hit.title, "path": hit.path,
                    "snippet": hit.snippet, "anchor": hit.anchor, "chunks": hit.chunks
                })
            })
            .collect();
        println!("{}", serde_json::to_string(&hits)?);
        return Ok(());
    }
    for hit in result.hits {
        println!(
            "{}  {}  {}\n{}\n{}",
            hit.meeting_id,
            hit.title,
            anchor(hit.anchor.as_ref()),
            hit.path.display(),
            hit.snippet
        );
    }
    Ok(())
}
pub fn reindex(args: ReindexArgs) -> Result<()> {
    let library = crate::open_library(args.library)?;
    if args.semantic {
        let config = crate::optional_config();
        notetaker_llm::search::reindex(
            &library,
            true,
            config.as_ref(),
            &crate::cancellation()?,
            &mut |p| {
                eprintln!(
                    "Поиск по смыслу: {}/{}; новых фрагментов {}; Local только по словам: {}",
                    p.completed, p.total, p.chunks, p.excluded_local
                )
            },
        )?;
    } else {
        library.reindex_full()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_accepts_optional_folder_including_unassigned() {
        let args = SearchArgs::try_parse_from(["search", "бюджет"]).unwrap();
        assert!(args.folder.is_none());
        for folder in ["client/project", ""] {
            let args =
                SearchArgs::try_parse_from(["search", "бюджет", "--folder", folder]).unwrap();
            assert_eq!(args.folder.as_deref(), Some(folder));
        }
    }
}
