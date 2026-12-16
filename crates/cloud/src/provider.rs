use anyhow::Result;
use notetaker_core::ArtifactContent;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountInfo {
    pub account: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_space: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_space: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadResult {
    /// Remote file identifier (Google Drive fileId or Yandex Disk path).
    pub remote_id: String,
}

pub trait CloudStorage {
    fn account_info(&mut self) -> Result<AccountInfo>;

    /// Ensures a remote directory path (relative to root, e.g. `notetaker/meetings/foo`)
    /// exists and returns its remote identifier (folder ID or normalized path).
    fn ensure_dir(&mut self, full_remote_dir: &str) -> Result<String>;

    /// Uploads or updates a file inside `parent_id` with file name `file_name`.
    fn upload_file(
        &mut self,
        parent_id: &str,
        full_remote_path: &str,
        file_name: &str,
        mime_type: &str,
        existing_remote_id: Option<&str>,
        content: &ArtifactContent,
    ) -> Result<UploadResult>;
}
