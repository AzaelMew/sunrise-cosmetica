//! Manual network probe (not part of the port, not a test): confirm that this crate's `ureq`
//! build (default-features=false, "tls" + "gzip") can reach the Cosmetica API and that `/auth`
//! answers with the shape `auth::login` expects. Sends no credentials.
//!
//! `cargo run --example probe_auth`

fn main() {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(20))
        .build();

    match agent
        .get("https://api.cloaks.gg/auth")
        .set("Accept", "application/json")
        .call()
    {
        Ok(response) => {
            let status = response.status();
            let text = response.into_string().unwrap_or_default();
            println!("status {status} body {text}");
        }
        Err(ureq::Error::Status(code, response)) => {
            println!(
                "status {code} body {}",
                response.into_string().unwrap_or_default()
            );
        }
        Err(ureq::Error::Transport(err)) => println!("transport error: {err}"),
    }
}
