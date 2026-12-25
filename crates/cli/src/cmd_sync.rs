use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Subcommand, ValueEnum};
use notetaker_cloud::{
    CloudConfig, CloudProviderKind, CloudTargetConfig, authorize_target_with_prompt,
    disconnect_target, save_client_secret, sync_target, target_status,
};
use notetaker_core::ExportSelection;
use notetaker_llm::OsCredentialStore;

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum ProviderArg {
    Yandex,
    Gdrive,
}

impl From<ProviderArg> for CloudProviderKind {
    fn from(value: ProviderArg) -> Self {
        match value {
            ProviderArg::Yandex => Self::YandexDisk,
            ProviderArg::Gdrive => Self::GoogleDrive,
        }
    }
}

#[derive(Subcommand)]
pub enum Command {
    /// Authorize a cloud disk account via browser OAuth 2.0 + PKCE.
    Auth {
        provider: ProviderArg,
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        remote_root: Option<String>,
        #[arg(long)]
        client_id: Option<String>,
        #[arg(long)]
        client_secret: Option<String>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        include_local: bool,
    },
    /// Show configured cloud targets and sync status.
    Status {
        #[arg(long)]
        library: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Upload selected data to configured cloud targets.
    Run {
        #[arg(long)]
        library: Option<PathBuf>,
        #[arg(long)]
        target: Option<String>,
        #[arg(long, value_name = "ID_OR_PATH")]
        meeting: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// Remove a cloud target and delete its stored OAuth tokens.
    Disconnect {
        target_id: String,
        #[arg(long)]
        library: Option<PathBuf>,
    },
}

pub fn run(args: Args) -> Result<()> {
    let store = OsCredentialStore;
    match args.command {
        Command::Auth {
            provider,
            label,
            remote_root,
            client_id,
            client_secret,
            all,
            include_local,
        } => {
            let cancel = crate::cancellation()?;
            let mut target = CloudTargetConfig::new(provider.into(), label);
            if let Some(root) = remote_root {
                target.remote_root = root;
            }
            target.oauth_client_id = client_id;
            target.include_local = include_local;
            if all {
                target.selection = ExportSelection::everything();
            }
            if let Some(secret) = client_secret.as_deref() {
                save_client_secret(&store, &target.id, Some(secret))?;
            }
            let info = authorize_target_with_prompt(
                &mut target,
                &store,
                &cancel,
                |url| {
                    eprintln!("Откройте ссылку в браузере для входа:\n{url}");
                    let _ = notetaker_runtime::platform::open_url(url);
                    Ok(())
                },
                |prompt| {
                    eprintln!(
                        "Введите код подтверждения в браузере ({}): {}",
                        prompt.verification_url, prompt.user_code
                    );
                },
            )?;
            let mut cfg = CloudConfig::load()?;
            cfg.upsert_target(target.clone())?;
            cfg.save()?;
            println!(
                "Подключено: {} ({}) [id={}]",
                target.label, info.account, target.id
            );
            Ok(())
        }
        Command::Status { library, json } => {
            let lib = crate::open_library(library)?;
            let cfg = CloudConfig::load()?;
            let statuses: Vec<_> = cfg
                .targets
                .iter()
                .map(|t| target_status(&lib, t, &store))
                .collect();
            if json {
                println!("{}", serde_json::to_string_pretty(&statuses)?);
            } else if statuses.is_empty() {
                println!(
                    "Облачные подключения не настроены. Используйте `notetaker sync auth yandex|gdrive`."
                );
            } else {
                for s in statuses {
                    let state = if s.authorized {
                        "авторизован"
                    } else {
                        "требует входа"
                    };
                    let auto = if s.target.auto_upload {
                        "авто"
                    } else {
                        "вручную"
                    };
                    println!(
                        "{}  [{}]  {}  папка: {}  ({})  файлов: {}",
                        s.target.id,
                        state,
                        s.target.label,
                        s.target.remote_root,
                        auto,
                        s.synced_files
                    );
                    if let Some(err) = s.last_error {
                        println!("  ошибка: {err}");
                    }
                }
            }
            Ok(())
        }
        Command::Run {
            library,
            target,
            meeting,
            dry_run,
            json,
        } => {
            if notetaker_core::policy::ManagedPolicy::load()?.disable_cloud_sync == Some(true) {
                bail!("Облачная синхронизация запрещена политикой организации.");
            }
            let cancel = crate::cancellation()?;
            let (lib, meeting_id) = if let Some(ref spec) = meeting {
                let (lib, m) = crate::cmd_show::resolve(library, spec)?;
                (lib, Some(m.read_meta()?.id))
            } else {
                (crate::open_library(library)?, None)
            };
            let cfg = CloudConfig::load()?;
            let targets: Vec<_> = match target {
                Some(ref id) => vec![
                    cfg.find_target(id)
                        .with_context(|| format!("Подключение {id} не найдено"))?
                        .clone(),
                ],
                None => cfg.targets.iter().filter(|t| t.enabled).cloned().collect(),
            };
            if targets.is_empty() {
                bail!(
                    "Нет активных облачных подключений. Запустите `notetaker sync auth yandex|gdrive`."
                );
            }
            let user_name = notetaker_core::configured_user_name().unwrap_or_default();
            let mut reports = Vec::new();
            for t in &targets {
                let report = sync_target(
                    &lib,
                    t,
                    &store,
                    &user_name,
                    meeting_id,
                    dry_run,
                    &cancel,
                    |_| {},
                )?;
                reports.push(report);
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&reports)?);
            } else {
                for r in reports {
                    let verb = if dry_run {
                        "К выгрузке"
                    } else {
                        "Выгружено"
                    };
                    println!(
                        "{}: {verb} {}, без изменений {}, пропущено Local {}, ошибок {}",
                        r.target_id, r.uploaded, r.skipped_unchanged, r.skipped_local, r.failed
                    );
                    for err in r.errors {
                        eprintln!("  ошибка: {err}");
                    }
                }
            }
            Ok(())
        }
        Command::Disconnect { target_id, library } => {
            let lib = crate::open_library(library)?;
            let mut cfg = CloudConfig::load()?;
            disconnect_target(&lib, &mut cfg, &target_id, &store)?;
            cfg.save()?;
            println!("Подключение {target_id} удалено.");
            Ok(())
        }
    }
}
