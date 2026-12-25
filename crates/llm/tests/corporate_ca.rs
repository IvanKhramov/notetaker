//! Run against a controlled HTTPS endpoint with a private CA, before and after
//! provisioning trust. No credentials, meeting data or redirect following.
use std::time::Duration;

#[test]
#[ignore = "requires NOTETAKER_CA_TEST_URL and a controlled TLS server"]
fn corporate_ca() -> anyhow::Result<()> {
    let url = reqwest::Url::parse(&std::env::var("NOTETAKER_CA_TEST_URL")?)?;
    anyhow::ensure!(
        url.scheme() == "https" && url.username().is_empty() && url.password().is_none()
    );
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()?;
    // Any HTTP response proves the TLS handshake succeeded.
    client.get(url).send()?;
    Ok(())
}
