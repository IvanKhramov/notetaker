//! Blocking LLM providers, templates, and note enhancement with bounded context.
//!
//! Load [`Config`], select a [`ProviderConfig`], call [`create_provider`] for the
//! meeting mode, then call [`enhance_meeting`]. Callbacks receive final Markdown
//! deltas only; intermediate map/reduce summaries are kept internal.
pub mod analysis;
pub mod calendar;
mod chat;
mod cli;
mod config;
pub mod config_write;
mod credentials;
mod drafts;
pub mod followup;
pub use followup::{FollowUpKind, format_offline_action_digest, generate_followup};
pub mod ktalk;
pub mod live;
mod people;
pub mod search;
pub mod trackers;
pub mod verify;
pub use people::{PeopleBrief, person_brief, person_brief_in_folder, summarize_digest};
pub use verify::{
    RespelledTerm, SummaryVerification, TranscriptWindow, accepts_verification,
    contains_meta_commentary, deduplicate_twins, destination_fingerprint, local_window_text,
    read_summary_verification, respell_latin, transcript_windows, ungrounded_tokens,
    without_invented_reason, write_summary_verification,
};
mod enhance;
pub use drafts::{Brief, FollowupKind, brief, followup, render_followup, strip_internal};
mod local;
mod provider;
mod template;

pub use analysis::{
    AnalysisPreset, AnalysisPresetInfo, AnalysisRequest, AnalysisScope,
    presets as analysis_presets, run_analysis, run_analysis_with_provider,
};
pub use chat::{ChatResult, ChatScope, ChatTurn, Citation, ask, ask_and_save};
pub use config::{
    Config, Defaults, KeySource, ModelChoice, ProviderConfig, ProviderKind, Scenario, Scenarios,
};
pub use enhance::{
    EnhanceResult, TitleChange, clean_transcript_for_sharing, create_summary_provider, enhance,
    enhance_meeting, enhance_meeting_if_unedited, enhance_meeting_verified, estimate_tokens,
    summary_candidate,
};
pub use provider::{CompletionRequest, HttpProvider, OutputLimit, Provider};
pub use template::{
    Template, TemplateDetail, delete_user_template, duplicate_template, list_templates_detailed,
    save_user_template,
};

pub use cli::{Cancellation, CliProvider, find_cli, install_cli, login};
pub use credentials::{CredentialNotFound, CredentialStore, OsCredentialStore, resolve_key};

pub fn create_provider(
    config: ProviderConfig,
    mode: notetaker_core::Mode,
    cancel: Cancellation,
) -> anyhow::Result<Box<dyn Provider>> {
    if config.kind.is_cli() {
        Ok(Box::new(CliProvider::new(config, mode, cancel)?))
    } else if config.kind == ProviderKind::Builtin {
        Ok(Box::new(
            HttpProvider::builtin(config, mode)?.with_cancellation(cancel),
        ))
    } else {
        Ok(Box::new(
            HttpProvider::new(config, mode)?.with_cancellation(cancel),
        ))
    }
}
