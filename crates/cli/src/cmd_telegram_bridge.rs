//! Self-hosted, allowlisted bridge. Only the bot API sees the bot token.
use crate::cmd_watch_inbox::Importer;
use anyhow::{Context, Result, ensure};
use notetaker_llm::{CredentialStore, OsCredentialStore};
use notetaker_pipeline::{
    ImportSource,
    watch_inbox::{staged_media, supported},
};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal, Write},
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

const KEY: &str = "telegram-bridge";
const ENV: &str = "NOTETAKER_TELEGRAM_BOT_TOKEN";

#[derive(clap::Args)]
pub struct Args {
    /// Store the environment variable or a token piped over stdin in the OS keyring.
    #[arg(long)]
    set_token: bool,
    #[arg(long,required_unless_present="set_token",allow_negative_numbers=true,num_args=1..)]
    allow_chat: Vec<i64>,
    #[arg(long)]
    folder: Option<String>,
    /// Local restricts AI processing. Replies still go to the authorized Telegram chat.
    #[arg(long,default_value="local",value_parser=["local","hybrid"])]
    mode: String,
    #[arg(long,default_value_t=2,value_parser=clap::value_parser!(u64).range(1..=50))]
    poll_secs: u64,
}

fn credential(
    store: &dyn CredentialStore,
    env: Option<String>,
    set: bool,
) -> Result<Option<String>> {
    let token = match env {
        Some(value) => value,
        None if set => {
            ensure!(
                !io::stdin().is_terminal(),
                "Pipe the token via stdin or set {ENV}"
            );
            let mut line = String::new();
            io::stdin().read_line(&mut line)?;
            line.trim().to_owned()
        }
        None => store.read(KEY)?,
    };
    ensure!(
        token.split_once(':').is_some_and(|(id, key)| !id.is_empty()
            && id.bytes().all(|b| b.is_ascii_digit())
            && !key.is_empty()
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))),
        "Invalid Telegram credential"
    );
    if set {
        store.write(KEY, &token)?;
        Ok(None)
    } else {
        Ok(Some(token))
    }
}

#[derive(Debug, PartialEq)]
enum Payload<'a> {
    File(&'a str),
    Url(&'a str),
}
fn route<'a>(message: &'a Value, allowed: &[i64]) -> Option<(i64, Payload<'a>)> {
    let chat = message["chat"]["id"].as_i64()?;
    if !allowed.contains(&chat) {
        return None;
    }
    for field in ["voice", "audio", "video", "video_note", "document"] {
        let media = &message[field];
        if let Some(id) = media["file_id"].as_str() {
            if field == "document" {
                let mime = media["mime_type"].as_str().unwrap_or("");
                if !mime.starts_with("audio/")
                    && !mime.starts_with("video/")
                    && !media["file_name"]
                        .as_str()
                        .is_some_and(|s| supported(Path::new(s)))
                {
                    return None;
                }
            }
            return Some((chat, Payload::File(id)));
        }
    }
    let url = message["text"]
        .as_str()?
        .split_whitespace()
        .find(|s| s.starts_with("https://"))?;
    Some((
        chat,
        Payload::Url(url.trim_end_matches([',', '.', ';', ')'])),
    ))
}

struct Bot(String);
impl Bot {
    fn request(&self, path: &str, body: Option<Value>) -> Result<Vec<u8>> {
        // No token or message content in argv, stderr, curlrc, or temporary files.
        let url = if body.is_some() {
            format!("https://api.telegram.org/bot{}/{path}", self.0)
        } else {
            ensure!(
                !path.is_empty()
                    && path
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-/".contains(&b))
                    && !path.contains(".."),
                "Invalid media path"
            );
            format!("https://api.telegram.org/file/bot{}/{path}", self.0)
        };
        let mut child = Command::new("curl")
            .env_remove(ENV)
            .args([
                "-q",
                "--silent",
                "--fail",
                "--globoff",
                "--proto",
                "=https",
                "--connect-timeout",
                "10",
                "--max-time",
                "75",
                "--max-filesize",
                "20971520",
                "--config",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut input = child.stdin.take().context("curl stdin")?;
        let write = (|| -> Result<()> {
            writeln!(input, "url = \"{url}\"")?;
            if let Some(data) = body {
                writeln!(input, "header = \"Content-Type: application/json\"")?;
                writeln!(
                    input,
                    "data = {}",
                    serde_json::to_string(&data.to_string())?
                )?;
            }
            Ok(())
        })();
        drop(input);
        let output = child.wait_with_output()?;
        write?;
        ensure!(output.status.success(), "Telegram request failed");
        Ok(output.stdout)
    }
    fn api(&self, method: &str, data: Value) -> Result<Value> {
        let mut response: Value = serde_json::from_slice(&self.request(method, Some(data))?)?;
        ensure!(response["ok"] == true, "Telegram API error");
        Ok(response["result"].take())
    }
    fn process(&self, importer: &Importer, payload: Payload<'_>) -> Result<String> {
        let temp;
        let source = match payload {
            Payload::Url(url) => ImportSource::Url(url.into()),
            Payload::File(id) => {
                let info = self.api("getFile", json!({"file_id":id}))?;
                let path = info["file_path"].as_str().context("Missing file path")?;
                temp = staged_media(&self.request(path, None)?)?;
                ImportSource::UntrustedFile(temp.to_path_buf())
            }
        };
        let meeting = importer.import(source, None, importer.auto_summary)?;
        let title = meeting.read_meta()?.title;
        let mut excerpt = meeting.read_enhanced()?;
        if excerpt.trim().is_empty() {
            for segment in meeting.read_transcript()?.segments {
                excerpt.push_str(&segment.text);
                excerpt.push(' ');
                if excerpt.len() > 3000 {
                    break;
                }
            }
        }
        Ok(format!("{title}\n{}", excerpt.trim())
            .chars()
            .take(1200)
            .collect())
    }
}

pub fn run(args: Args) -> Result<()> {
    let Some(token) = credential(&OsCredentialStore, std::env::var(ENV).ok(), args.set_token)?
    else {
        return Ok(());
    };
    let bot = Bot(token);
    let importer = Importer::new(args.folder, &args.mode)?;
    let mut offset = 0;
    while !importer.cancel.is_cancelled() {
        let updates = match bot.api(
            "getUpdates",
            json!({"offset":offset,"timeout":args.poll_secs,"allowed_updates":["message"]}),
        ) {
            Ok(value) => value,
            Err(e) => {
                eprintln!("{e}");
                std::thread::sleep(Duration::from_secs(args.poll_secs));
                continue;
            }
        };
        for update in updates.as_array().context("Invalid update batch")? {
            if importer.cancel.is_cancelled() {
                break;
            }
            offset = update["update_id"].as_i64().context("Missing update ID")? + 1;
            let Some((chat, payload)) = route(&update["message"], &args.allow_chat) else {
                continue;
            };
            let reply = bot
                .process(&importer, payload)
                .unwrap_or_else(|_| "Не удалось импортировать запись.".into());
            if let Err(e) = bot.api(
                "sendMessage",
                json!({"chat_id":chat,"text":reply,"link_preview_options":{"is_disabled":true}}),
            ) {
                eprintln!("{e}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cli_requires_chat_except_for_setup() {
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            args: Args,
        }
        assert!(Cli::try_parse_from(["bridge"]).is_err());
        assert!(Cli::try_parse_from(["bridge", "--set-token"]).is_ok());
        let parsed =
            Cli::try_parse_from(["bridge", "--allow-chat", "-42", "17", "--allow-chat", "3"])
                .unwrap();
        assert_eq!(parsed.args.allow_chat, [-42, 17, 3]);
        assert_eq!(parsed.args.mode, "local");
    }
    #[test]
    fn allowlist_before_media_or_url() {
        for field in ["voice", "audio", "video", "video_note", "document"] {
            let message =
                json!({"chat":{"id":-42},(field):{"file_id":"f","mime_type":"audio/ogg"}});
            assert_eq!(route(&message, &[42]), None);
            assert_eq!(route(&message, &[-42]), Some((-42, Payload::File("f"))));
        }
        let text = json!({"chat":{"id":42},"text":"watch https://example.org/clip.mp4."});
        assert_eq!(route(&text, &[]), None);
        assert_eq!(
            route(&text, &[42]),
            Some((42, Payload::Url("https://example.org/clip.mp4")))
        );
        assert_eq!(
            route(
                &json!({"chat":{"id":42},"document":{"file_id":"f","file_name":"a.pdf"}}),
                &[42]
            ),
            None
        );
        assert_eq!(
            route(&json!({"chat":{"id":"42"},"voice":{"file_id":"f"}}), &[42]),
            None
        );
    }
    #[test]
    fn credential_store_round_trip() -> Result<()> {
        #[derive(Default)]
        struct Store(std::cell::RefCell<String>);
        impl CredentialStore for Store {
            fn read(&self, id: &str) -> Result<String> {
                assert_eq!(id, KEY);
                Ok(self.0.borrow().clone())
            }
            fn write(&self, id: &str, value: &str) -> Result<()> {
                assert_eq!(id, KEY);
                self.0.replace(value.into());
                Ok(())
            }
        }
        let store = Store::default();
        let fake = Some("0:mock".to_owned());
        assert_eq!(credential(&store, fake.clone(), true)?, None);
        assert_eq!(credential(&store, None, false)?, fake);
        assert!(credential(&store, Some("0:bad\nurl".into()), true).is_err());
        Ok(())
    }
}
