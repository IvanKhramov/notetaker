//! Direct cloud disk authorization (browser OAuth 2.0 + PKCE) and selective auto-export.
pub mod config;
pub mod gdrive;
pub mod oauth;
pub mod provider;
pub mod sync;
pub mod yandex;

pub use config::{CloudConfig, CloudProviderKind, CloudTargetConfig};
pub use oauth::{
    DeviceCodePrompt, OAuthAppCredentials, OAuthEndpoints, StoredAccessToken,
    authorize_via_browser, authorize_via_device_code, delete_tokens, has_stored_tokens,
    resolve_client_credentials, save_client_secret, valid_access_token,
};
pub use provider::{AccountInfo, CloudStorage, UploadResult};
pub use sync::{
    PreviewCategory, SyncManifest, SyncPreviewDto, SyncProgress, SyncReport, TargetStatusSummary,
    authorize_target_in_browser, authorize_target_with_prompt, disconnect_target, load_manifest,
    preview_sync_plan, sync_target, sync_target_with_client, target_status,
};
