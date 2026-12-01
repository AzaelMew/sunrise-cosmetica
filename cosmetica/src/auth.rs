//! Cosmetica login: the Mojang "join server" handshake replayed against the Cosmetica auth server
//! (spec `SPEC-protocol.md` §2.2, Java `impl/CosmeticaSession.java:542-676`).
//!
//! Everything here is synchronous: the caller owns a `ureq::Agent` (connect/read timeouts, proxy,
//! user agent) so this module never invents transport policy of its own.
//!
//! Sequence, exactly as the Java does it:
//!
//! 1. `GET {api_base}/auth` -> `{ "url": "https://auth..." }` (`CosmeticaSession.java:548-556`)
//! 2. `POST {authURL}/java/key` `{"username": name}` -> `{sessionId, verifyToken, publicKey}`
//!    (`:561-574`); `400` -> `{code, message}` (`:575-588`)
//! 3. 16-byte shared secret from `SecureRandom` (`:594-595`)
//! 4. `serverId` = Minecraft hash of `"" || secret || publicKey` (`:598`, `:693-714`)
//! 5. `POST https://sessionserver.mojang.com/session/minecraft/join`
//!    `{accessToken, selectedProfile (undashed uuid), serverId}` (`:601-612`)
//! 6. RSA/OAEP-SHA1 encrypt the raw secret and the ASCII verify token, base64 both (`:614-633`)
//! 7. `POST {authURL}/java/verify` `{secret, verifyToken, sessionId, useCloudSettings, modpackId?}`
//!    -> `{jwt, user}` (`:635-658`); `400` -> `{code, message}` (`:659-668`)
//!
//! The JWT's `sub` claim is the only identity source afterwards (`:439-445`), hence [`jwt_subject`].
//!
//! No `unwrap`, no `panic` on anything that came off the wire.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE, URL_SAFE_NO_PAD};
use rsa::Oaep;
use rsa::pkcs8::DecodePublicKey;
use rsa::rand_core::{CryptoRng, RngCore};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

/// Mojang session server "join" endpoint (`CosmeticaSession.java:606`).
pub const MOJANG_JOIN_URL: &str = "https://sessionserver.mojang.com/session/minecraft/join";

/// Upper bound for any response body echoed back inside an error, so a misbehaving server cannot
/// blow up memory or logs.
const MAX_ERR_BODY: usize = 512;

// ---------------------------------------------------------------------------------------------
// Minecraft / Java BigInteger hash
// ---------------------------------------------------------------------------------------------

/// SHA-1 over the concatenation of `parts`, rendered the way Java renders it in
/// `CosmeticaSession.combinedHash` (`CosmeticaSession.java:693-714`):
///
/// ```java
/// new BigInteger(MessageDigest.getInstance("SHA-1").digest(bytes)).toString(16)
/// ```
///
/// `BigInteger(byte[])` reads the digest as a **big-endian two's-complement** integer, so a digest
/// whose first byte has the high bit set is *negative* and prints with a leading `-`
/// (e.g. Notch's `4ed1f46b…`, jeb_'s `-7c9d5b00…`). Leading zero digits are not printed and the
/// value zero prints as `"0"`. This is deliberately **not** zero-padded hex — the session server
/// compares the string it is given against its own copy, and vanilla produces this shortened form.
pub fn minecraft_server_hash(parts: &[&[u8]]) -> String {
    let mut hasher = Sha1::new();
    for part in parts {
        hasher.update(part);
    }
    java_biginteger_hex(&hasher.finalize())
}

/// `new BigInteger(bytes).toString(16)` for a big-endian two's-complement byte array.
fn java_biginteger_hex(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::from("0");
    }

    let negative = bytes[0] & 0x80 != 0;
    // |value| == two's complement negation for a negative BigInteger.
    let magnitude = if negative {
        twos_complement_negate(bytes)
    } else {
        bytes.to_vec()
    };

    let mut out = String::with_capacity(magnitude.len() * 2 + 1);
    if negative {
        out.push('-');
    }

    // Emit hex digits, skipping leading zeros exactly like BigInteger.toString(16).
    let mut started = false;
    for byte in &magnitude {
        let hi = byte >> 4;
        let lo = byte & 0x0F;
        if started || hi != 0 {
            out.push(hex_digit(hi));
            started = true;
        }
        if started || lo != 0 {
            out.push(hex_digit(lo));
            started = true;
        }
    }

    if !started {
        // BigInteger.ZERO.toString(16) == "0"; an all-zero magnitude is unreachable for a 20-byte
        // SHA-1 digest, but stay total.
        return String::from("0");
    }

    out
}

fn hex_digit(nibble: u8) -> char {
    char::from(if nibble < 10 {
        b'0' + nibble
    } else {
        b'a' + nibble - 10
    })
}

/// Big-endian two's-complement negation (`|x|` for a negative `x`), same width as the input.
fn twos_complement_negate(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut carry = 1u16;
    for byte in bytes.iter().rev() {
        let v = u16::from(!*byte) + carry;
        out.push((v & 0xFF) as u8);
        carry = v >> 8;
    }
    out.reverse();
    out
}

// ---------------------------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginError {
    /// `GET /auth` failed (`GET_AUTH_SERVER_ERROR`, `CosmeticaSession.java:550-556`).
    AuthServer(String),
    /// `POST {authURL}/java/key` returned `400 {code, message}` (`:575-588`). For non-400 statuses
    /// `code` is the numeric status and `message` the (truncated) body; for a 200 that cannot be
    /// parsed `code` is `"malformed_response"`.
    Key { code: String, message: String },
    /// Mojang session join rejected the login (`:606-612`): HTTP status + body.
    MojangJoin(u16, String),
    /// `POST {authURL}/java/verify` returned `400 {code, message}` (`:659-668`); same conventions
    /// as [`LoginError::Key`].
    Verify { code: String, message: String },
    /// Key parsing or RSA encryption failed (`ENCRYPTION_ERROR`, `:619-633`).
    Crypto(String),
    /// Network-level failure (DNS, TLS, connect, read).
    Transport(String),
}

impl fmt::Display for LoginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoginError::AuthServer(m) => {
                write!(f, "failed to fetch the Cosmetica auth server url: {m}")
            }
            LoginError::Key { code, message } => {
                write!(f, "auth server rejected /java/key ({code}): {message}")
            }
            LoginError::MojangJoin(status, body) => {
                write!(
                    f,
                    "failed to join the Mojang session server (error code {status}): {body}"
                )
            }
            LoginError::Verify { code, message } => {
                write!(f, "auth server rejected /java/verify ({code}): {message}")
            }
            LoginError::Crypto(m) => write!(f, "crypto error: {m}"),
            LoginError::Transport(m) => write!(f, "transport error: {m}"),
        }
    }
}

impl std::error::Error for LoginError {}

// ---------------------------------------------------------------------------------------------
// Login input / output
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct LoginInput {
    /// Vanilla session access token (`api/CosmeticaAPI.java:274-296`).
    pub access_token: String,
    /// Profile uuid, dashed or undashed — both are accepted, dashes are stripped for Mojang
    /// (`CosmeticaSession.java:603`).
    pub uuid: String,
    pub username: String,
    /// Sent as `useCloudSettings` in the verify body (`:640`).
    pub use_cloud_settings: bool,
    /// Sent as `modpackId` only when present (`:641-643`).
    pub modpack_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LoginOutput {
    /// The Cosmetica JWT; pass it as `Authorization: Bearer <jwt>` (`:429-431`).
    pub jwt: String,
    /// The `user` object of the verify response (`CosmeticaUser`, `:646-655`). Kept for the
    /// wardrobe milestone; the sign-in flow reads `GET /users` instead.
    #[allow(dead_code)]
    pub user_json: Value,
}

// ---------------------------------------------------------------------------------------------
// Pure steps (unit-tested; no IO)
// ---------------------------------------------------------------------------------------------

/// Parsed `POST {authURL}/java/key` response (`CosmeticaSession.java:570-574`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyResponse {
    pub session_id: String,
    pub verify_token: String,
    /// `publicKey` — base64 of an X.509 `SubjectPublicKeyInfo` (`X509EncodedKeySpec`, `:615`).
    pub public_key_der: Vec<u8>,
}

/// Parse the `/java/key` 200 body. Missing/ill-typed fields are reported as
/// `Key { code: "malformed_response", .. }` — the Java would throw an NPE here.
pub fn parse_key_response(body: &Value) -> Result<KeyResponse, LoginError> {
    let field = |name: &str| -> Result<String, LoginError> {
        body.get(name)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| LoginError::Key {
                code: String::from("malformed_response"),
                message: format!("/java/key response is missing string field `{name}`"),
            })
    };

    let session_id = field("sessionId")?;
    let verify_token = field("verifyToken")?;
    let public_key_b64 = field("publicKey")?;
    let public_key_der = B64
        .decode(public_key_b64.as_bytes())
        .map_err(|e| LoginError::Key {
            code: String::from("malformed_response"),
            message: format!("/java/key publicKey is not valid base64: {e}"),
        })?;

    Ok(KeyResponse {
        session_id,
        verify_token,
        public_key_der,
    })
}

/// 16-byte shared secret (`CosmeticaSession.java:594-595`). `fill` is the injectable entropy
/// source; production passes [`system_fill`], tests pass a deterministic one.
pub fn generate_secret(
    fill: &mut dyn FnMut(&mut [u8]) -> Result<(), String>,
) -> Result<[u8; 16], LoginError> {
    let mut secret = [0u8; 16];
    fill(&mut secret)
        .map_err(|e| LoginError::Crypto(format!("no entropy for the shared secret: {e}")))?;
    Ok(secret)
}

/// Entropy source used by [`login`] — `SecureRandom.nextBytes` equivalent (`:594-595`).
pub fn system_fill(buf: &mut [u8]) -> Result<(), String> {
    getrandom::getrandom(buf).map_err(|e| e.to_string())
}

/// The `serverId` for both the Mojang join and the Cosmetica key handshake: the Minecraft hash of
/// the empty prefix, the shared secret and the server public key (`CosmeticaSession.java:598`;
/// the empty prefix is the server-hash prefix, `SPEC-protocol.md` §2.2 step 5).
pub fn server_id_for(secret: &[u8], public_key_der: &[u8]) -> String {
    minecraft_server_hash(&[b"", secret, public_key_der])
}

/// Mojang `join` body (`CosmeticaSession.java:601-604`): `selectedProfile` is the uuid with dashes
/// removed.
pub fn mojang_join_body(access_token: &str, uuid: &str, server_id: &str) -> Value {
    json!({
        "accessToken": access_token,
        "selectedProfile": strip_dashes(uuid),
        "serverId": server_id,
    })
}

/// Cosmetica `/java/verify` body (`CosmeticaSession.java:636-643`). `modpackId` is only present when
/// supplied. Key order is alphabetical — `serde_json`'s map is a `BTreeMap` (the `preserve_order`
/// feature is not enabled) — which is irrelevant to the server, that parses the object.
pub fn verify_body(
    secret_b64: &str,
    verify_token_b64: &str,
    session_id: &str,
    use_cloud_settings: bool,
    modpack_id: Option<&str>,
) -> Value {
    let mut body = serde_json::Map::new();
    body.insert(String::from("secret"), Value::from(secret_b64));
    body.insert(String::from("verifyToken"), Value::from(verify_token_b64));
    body.insert(String::from("sessionId"), Value::from(session_id));
    body.insert(
        String::from("useCloudSettings"),
        Value::from(use_cloud_settings),
    );
    if let Some(pack) = modpack_id {
        body.insert(String::from("modpackId"), Value::from(pack));
    }
    Value::Object(body)
}

/// uuid without dashes, lower-cased (Java `uuid.toString().replaceAll("-", "")`, `:603`).
pub fn strip_dashes(uuid: &str) -> String {
    uuid.chars()
        .filter(|c| *c != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

/// RSA/ECB/OAEPPadding == `OAEPWithSHA-1AndMGF1Padding` (`CosmeticaSession.java:623-629`; digest and
/// MGF1 digest both SHA-1, empty label) over an X.509 `SubjectPublicKeyInfo`.
pub fn encrypt_oaep(public_key_der: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, LoginError> {
    encrypt_oaep_with_rng(public_key_der, plaintext, &mut SystemRng)
}

/// [`encrypt_oaep`] with an explicit RNG (tests, or a caller that owns its entropy).
pub fn encrypt_oaep_with_rng<R: CryptoRng + RngCore>(
    public_key_der: &[u8],
    plaintext: &[u8],
    rng: &mut R,
) -> Result<Vec<u8>, LoginError> {
    let key = rsa::RsaPublicKey::from_public_key_der(public_key_der)
        .map_err(|e| LoginError::Crypto(format!("invalid server public key: {e}")))?;
    key.encrypt(rng, Oaep::new::<Sha1>(), plaintext)
        .map_err(|e| LoginError::Crypto(format!("RSA/OAEP encryption failed: {e}")))
}

/// Both base64'd ciphertexts for the verify body (`CosmeticaSession.java:626-629`): the raw 16-byte
/// secret and the ASCII verify token, encrypted with the same key.
pub fn encrypt_credentials(
    public_key_der: &[u8],
    secret: &[u8],
    verify_token: &str,
) -> Result<(String, String), LoginError> {
    let secret_ct = encrypt_oaep(public_key_der, secret)?;
    let token_ct = encrypt_oaep(public_key_der, verify_token.as_bytes())?;
    Ok((B64.encode(secret_ct), B64.encode(token_ct)))
}

/// The `sub` claim of a JWT (middle segment), which is the account uuid
/// (`CosmeticaSession.java:439-445`). `None` for anything malformed.
pub fn jwt_subject(jwt: &str) -> Option<String> {
    jwt_payload(jwt)?.get("sub")?.as_str().map(str::to_owned)
}

/// Decoded JWT payload (middle segment) as JSON.
pub fn jwt_payload(jwt: &str) -> Option<Value> {
    let payload = jwt.split('.').nth(1)?;
    let raw = URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| URL_SAFE.decode(payload))
        .ok()?;
    serde_json::from_slice(&raw).ok()
}

// ---------------------------------------------------------------------------------------------
// Entropy plumbing
// ---------------------------------------------------------------------------------------------

/// `getrandom`-backed RNG for the rsa crate. `fill_bytes` cannot fail, so on a total entropy
/// failure it zero-fills rather than panicking (the OAEP seed would be non-random but the ciphertext
/// stays well-formed); [`system_fill`] is used directly wherever failure can be reported.
pub struct SystemRng;

impl RngCore for SystemRng {
    fn next_u32(&mut self) -> u32 {
        let mut buf = [0u8; 4];
        self.fill_bytes(&mut buf);
        u32::from_ne_bytes(buf)
    }

    fn next_u64(&mut self) -> u64 {
        let mut buf = [0u8; 8];
        self.fill_bytes(&mut buf);
        u64::from_ne_bytes(buf)
    }

    fn fill_bytes(&mut self, dest: &mut [u8]) {
        if getrandom::getrandom(dest).is_err() {
            dest.fill(0);
        }
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rsa::rand_core::Error> {
        getrandom::getrandom(dest).map_err(rsa::rand_core::Error::new)
    }
}

impl CryptoRng for SystemRng {}

// ---------------------------------------------------------------------------------------------
// Login
// ---------------------------------------------------------------------------------------------

/// Full login with system entropy. See [`login_with`].
pub fn login(
    agent: &ureq::Agent,
    api_base: &str,
    input: &LoginInput,
) -> Result<LoginOutput, LoginError> {
    login_with(agent, api_base, input, &mut system_fill)
}

/// Full login sequence of `CosmeticaSession.login` (`CosmeticaSession.java:542-676`).
///
/// `fill` supplies the 16-byte shared secret; everything else comes off the wire. The caller is
/// responsible for deauthenticating an existing session first (`:545`) — this function is stateless.
pub fn login_with(
    agent: &ureq::Agent,
    api_base: &str,
    input: &LoginInput,
    fill: &mut dyn FnMut(&mut [u8]) -> Result<(), String>,
) -> Result<LoginOutput, LoginError> {
    // 1. Resolve the auth server.
    let auth_url = auth_server(agent, api_base)?;
    let auth_url = auth_url.trim_end_matches('/').to_owned();

    // 2. Start the handshake.
    let key = request_key(agent, &auth_url, &input.username)?;

    // 3+4. Shared secret and server id.
    let secret = generate_secret(fill)?;
    let server_id = server_id_for(&secret, &key.public_key_der);

    // 5. Mojang join.
    mojang_join(agent, &input.access_token, &input.uuid, &server_id)?;

    // 6. Encrypt secret + verify token.
    let (secret_b64, token_b64) =
        encrypt_credentials(&key.public_key_der, &secret, &key.verify_token)?;

    // 7. Verify with the auth server.
    let body = verify_body(
        &secret_b64,
        &token_b64,
        &key.session_id,
        input.use_cloud_settings,
        input.modpack_id.as_deref(),
    );
    let (status, text) = post_json(agent, &format!("{auth_url}/java/verify"), &body)?;

    if status == 200 {
        let value = parse_body(&text).ok_or_else(|| LoginError::Verify {
            code: String::from("malformed_response"),
            message: truncate(&text),
        })?;
        let jwt = value
            .get("jwt")
            .and_then(Value::as_str)
            .ok_or_else(|| LoginError::Verify {
                code: String::from("malformed_response"),
                message: String::from("/java/verify response is missing `jwt`"),
            })?;
        Ok(LoginOutput {
            jwt: jwt.to_owned(),
            user_json: value.get("user").cloned().unwrap_or(Value::Null),
        })
    } else if status == 400 {
        let (code, message) = code_and_message(&text);
        Err(LoginError::Verify { code, message })
    } else {
        Err(LoginError::Verify {
            code: status.to_string(),
            message: truncate(&text),
        })
    }
}

/// `GET /auth` -> auth server base url (`CosmeticaSession.java:548-556`).
fn auth_server(agent: &ureq::Agent, api_base: &str) -> Result<String, LoginError> {
    let url = format!("{}/auth", api_base.trim_end_matches('/'));
    let (status, text) = get_text(agent, &url)?;

    if status != 200 {
        return Err(LoginError::AuthServer(format!(
            "error code {status}: {}",
            truncate(&text)
        )));
    }

    parse_body(&text)
        .and_then(|v| v.get("url").and_then(Value::as_str).map(str::to_owned))
        .ok_or_else(|| {
            LoginError::AuthServer(format!("malformed /auth response: {}", truncate(&text)))
        })
}

/// `POST {authURL}/java/key` (`CosmeticaSession.java:561-591`).
fn request_key(
    agent: &ureq::Agent,
    auth_url: &str,
    username: &str,
) -> Result<KeyResponse, LoginError> {
    let body = json!({ "username": username });
    let (status, text) = post_json(agent, &format!("{auth_url}/java/key"), &body)?;

    if status == 200 {
        let value = parse_body(&text).ok_or_else(|| LoginError::Key {
            code: String::from("malformed_response"),
            message: truncate(&text),
        })?;
        parse_key_response(&value)
    } else if status == 400 {
        let (code, message) = code_and_message(&text);
        Err(LoginError::Key { code, message })
    } else {
        Err(LoginError::Key {
            code: status.to_string(),
            message: truncate(&text),
        })
    }
}

/// `POST https://sessionserver.mojang.com/session/minecraft/join` (`CosmeticaSession.java:601-612`).
fn mojang_join(
    agent: &ureq::Agent,
    access_token: &str,
    uuid: &str,
    server_id: &str,
) -> Result<(), LoginError> {
    let body = mojang_join_body(access_token, uuid, server_id);
    let (status, text) = post_json(agent, MOJANG_JOIN_URL, &body)?;
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(LoginError::MojangJoin(status, truncate(&text)))
    }
}

// ---------------------------------------------------------------------------------------------
// HTTP helpers (ureq 2)
// ---------------------------------------------------------------------------------------------

fn post_json(agent: &ureq::Agent, url: &str, body: &Value) -> Result<(u16, String), LoginError> {
    // `send_json` is behind ureq's `json` feature, which this crate does not enable — set the
    // header the way `util/Response.java:156` does and send the serialised body.
    let payload = body.to_string();
    match agent
        .post(url)
        .set("Content-Type", "application/json")
        .send_string(&payload)
    {
        Ok(response) => Ok((response.status(), read_body(response))),
        Err(ureq::Error::Status(status, response)) => Ok((status, read_body(response))),
        Err(ureq::Error::Transport(err)) => {
            Err(LoginError::Transport(format!("POST {url}: {err}")))
        }
    }
}

fn get_text(agent: &ureq::Agent, url: &str) -> Result<(u16, String), LoginError> {
    match agent.get(url).call() {
        Ok(response) => Ok((response.status(), read_body(response))),
        Err(ureq::Error::Status(status, response)) => Ok((status, read_body(response))),
        Err(ureq::Error::Transport(err)) => Err(LoginError::Transport(format!("GET {url}: {err}"))),
    }
}

fn read_body(response: ureq::Response) -> String {
    // `into_string` caps at 10 MiB and validates UTF-8; a failure just means "no body".
    response.into_string().unwrap_or_default()
}

fn parse_body(text: &str) -> Option<Value> {
    serde_json::from_str(text.trim()).ok()
}

/// Java `{code, message}` error bodies (`CosmeticaSession.java:578-579`, `:662-663`).
fn code_and_message(text: &str) -> (String, String) {
    match parse_body(text) {
        Some(value) => {
            let code = value
                .get("code")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| String::from("unknown"));
            let message = value
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| truncate(text));
            (code, message)
        }
        None => (String::from("unknown"), truncate(text)),
    }
}

fn truncate(text: &str) -> String {
    let text = text.trim();
    if text.len() <= MAX_ERR_BODY {
        return text.to_owned();
    }
    let mut end = MAX_ERR_BODY;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::pkcs8::EncodePublicKey;
    use rsa::{RsaPrivateKey, RsaPublicKey};

    #[test]
    fn minecraft_hash_vectors() {
        // gist.github.com/unascribed/70e830d471d6a3272e3f, as cited at CosmeticaSession.java:708
        assert_eq!(
            minecraft_server_hash(&[b"Notch"]),
            "4ed1f46bbe04bc756bcb17c0c7ce3e4632f06a48"
        );
        assert_eq!(
            minecraft_server_hash(&[b"jeb_"]),
            "-7c9d5b0044c130109a5d7b5fb5c317c02b4e28c1"
        );
        assert_eq!(
            minecraft_server_hash(&[b"simon"]),
            "88e16a1019277b15d58faf0541e11910eb756f6"
        );
    }

    #[test]
    fn minecraft_hash_is_a_concatenation() {
        assert_eq!(
            minecraft_server_hash(&[b"No", b"tch"]),
            minecraft_server_hash(&[b"Notch"])
        );
        assert_eq!(
            minecraft_server_hash(&[b"", b"Notch", b""]),
            minecraft_server_hash(&[b"Notch"])
        );
        // the empty prefix of server_id_for is therefore a no-op
        assert_eq!(
            server_id_for(b"Notch", b""),
            minecraft_server_hash(&[b"", b"Notch"])
        );
    }

    #[test]
    fn minecraft_hash_matches_java_biginteger() {
        // Golden values computed with the JDK (jdk 27): new BigInteger(MessageDigest SHA-1
        // digest).toString(16) over the concatenated parts, i.e. CosmeticaSession.java:693-714.
        assert_eq!(
            minecraft_server_hash(&[b""]),
            "-25c65c11a194b4f2cdaa40106a9fe76f5027f8f7"
        );
        assert_eq!(
            minecraft_server_hash(&[b"abc"]),
            "-5666c1c9b8f97e9545c1da8e87af3d93632f2763"
        );

        let secret: Vec<u8> = (0..16u32).map(|i| (i * 17 + 3) as u8).collect();
        let key = [0x30u8, 0x82, 0x01, 0x22, 0x30, 0x0d, 0x06, 0x09, 0x2a];
        assert_eq!(
            minecraft_server_hash(&[b"", &secret, &key]),
            "-3d61f16f6997bab78a53877c3d16271ae3348538"
        );
        assert_eq!(
            minecraft_server_hash(&[b"", &secret, &[]]),
            "-4f60531983a4061ae7ae537b56460927427ba2e5"
        );
    }

    #[test]
    fn java_biginteger_hex_semantics() {
        // Every pair below is `bytes -> new BigInteger(bytes).toString(16)` printed by the JDK.
        assert_eq!(java_biginteger_hex(&[0, 0, 0]), "0");
        assert_eq!(java_biginteger_hex(&[0, 0, 0x0A]), "a");
        assert_eq!(java_biginteger_hex(&[0x0F, 0x00]), "f00");
        assert_eq!(
            java_biginteger_hex(&[
                0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0x01, 0x23, 0x45, 0x67, 0x89, 0xAB,
                0xCD, 0xEF, 0x01, 0x23, 0x45, 0x67
            ]),
            "123456789abcdef0123456789abcdef01234567"
        );
        assert_eq!(java_biginteger_hex(&[0xFF]), "-1");
        assert_eq!(java_biginteger_hex(&[0xFE]), "-2");
        assert_eq!(java_biginteger_hex(&[0xFF, 0xFF, 0xFF]), "-1");
        assert_eq!(java_biginteger_hex(&[0x80, 0x00, 0x01]), "-7fffff");
        let mut bytes = [0u8; 20];
        bytes[0] = 0x80;
        assert_eq!(java_biginteger_hex(&bytes), format!("-8{}", "0".repeat(39)));
    }

    #[test]
    fn server_id_matches_reference_shape() {
        let secret = [0x11u8; 16];
        let der = [0x30u8, 0x82, 0x01, 0x22];
        let id = server_id_for(&secret, &der);
        // Signed hex, never zero-padded: at most 40 digits.
        assert!(id.trim_start_matches('-').len() <= 40);
        assert!(!id.is_empty());
        assert!(id.chars().all(|c| c == '-' || c.is_ascii_hexdigit()));
        assert_eq!(id, minecraft_server_hash(&[b"", &secret, &der]));
    }

    #[test]
    fn rsa_oaep_sha1_roundtrip() {
        // Generated test key: never a real Mojang/Cosmetica key.
        let mut rng = SystemRng;
        let private = RsaPrivateKey::new(&mut rng, 1024).expect("test key generation");
        let public = RsaPublicKey::from(&private);
        let der = public
            .to_public_key_der()
            .expect("encode spki")
            .as_bytes()
            .to_vec();

        let secret = [0x2Au8; 16];
        let ciphertext = encrypt_oaep(&der, &secret).expect("encrypt");
        // 1024-bit modulus -> 128-byte ciphertext
        assert_eq!(ciphertext.len(), 128);

        let plain = private
            .decrypt(Oaep::new::<Sha1>(), &ciphertext)
            .expect("decrypt");
        assert_eq!(plain, secret);

        // verify token path: ASCII bytes, same key, and OAEP padding is randomised
        let token = "0123456789abcdef";
        let a = encrypt_oaep(&der, token.as_bytes()).expect("encrypt token");
        let b = encrypt_oaep(&der, token.as_bytes()).expect("encrypt token");
        assert_ne!(
            a, b,
            "OAEP must randomise padding like Java's OAEPParameterSpec default"
        );
        assert_eq!(
            private.decrypt(Oaep::new::<Sha1>(), &a).expect("decrypt"),
            token.as_bytes()
        );

        // encrypt_credentials = base64 of both, standard alphabet with padding
        let (secret_b64, token_b64) =
            encrypt_credentials(&der, &secret, token).expect("credentials");
        assert_eq!(B64.decode(secret_b64).expect("b64 secret").len(), 128);
        assert_eq!(
            private
                .decrypt(
                    Oaep::new::<Sha1>(),
                    &B64.decode(token_b64).expect("b64 token")
                )
                .expect("decrypt"),
            token.as_bytes()
        );
    }

    #[test]
    fn rsa_rejects_foreign_key_bytes() {
        let err = encrypt_oaep(b"not a public key", b"x");
        assert!(matches!(err, Err(LoginError::Crypto(_))), "got {err:?}");
    }

    #[test]
    fn verify_body_shape() {
        let body = verify_body("c2VjcmV0", "dG9rZW4", "session-1", true, Some("modpack-9"));
        let mut keys: Vec<&str> = body
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "modpackId",
                "secret",
                "sessionId",
                "useCloudSettings",
                "verifyToken"
            ]
        );
        assert_eq!(body["secret"], "c2VjcmV0");
        assert_eq!(body["verifyToken"], "dG9rZW4");
        assert_eq!(body["sessionId"], "session-1");
        assert_eq!(body["useCloudSettings"], true);
        assert_eq!(body["modpackId"], "modpack-9");

        // modpackId is omitted entirely when absent (CosmeticaSession.java:641-643)
        let body = verify_body("s", "t", "id", false, None);
        assert!(body.get("modpackId").is_none());
        assert_eq!(body["useCloudSettings"], false);
        assert_eq!(body.as_object().expect("object").len(), 4);
    }

    #[test]
    fn mojang_join_body_shape() {
        let body = mojang_join_body(
            "token",
            "069A79F4-44E9-4726-A5BE-FCA90E38AAF5",
            "4ed1f46bbe04bc756bcb17c0c7ce3e4632f06a48",
        );
        assert_eq!(body["accessToken"], "token");
        assert_eq!(body["selectedProfile"], "069a79f444e94726a5befca90e38aaf5");
        assert_eq!(body["serverId"], "4ed1f46bbe04bc756bcb17c0c7ce3e4632f06a48");
        assert_eq!(body.as_object().expect("object").len(), 3);

        assert_eq!(
            strip_dashes("069a79f444e94726a5befca90e38aaf5"),
            "069a79f444e94726a5befca90e38aaf5"
        );
    }

    #[test]
    fn key_response_parsing() {
        let der = vec![0x30u8, 0x82, 0x01];
        let value = json!({
            "sessionId": "abc",
            "verifyToken": "def",
            "publicKey": B64.encode(&der),
        });
        let parsed = parse_key_response(&value).expect("parse");
        assert_eq!(parsed.session_id, "abc");
        assert_eq!(parsed.verify_token, "def");
        assert_eq!(parsed.public_key_der, der);

        let missing = parse_key_response(&json!({ "sessionId": "abc" }));
        assert!(
            matches!(missing, Err(LoginError::Key { ref code, .. }) if code == "malformed_response")
        );

        let bad_b64 = parse_key_response(&json!({
            "sessionId": "abc", "verifyToken": "def", "publicKey": "!!!not base64!!!"
        }));
        assert!(
            matches!(bad_b64, Err(LoginError::Key { ref code, .. }) if code == "malformed_response")
        );
    }

    #[test]
    fn secret_generation_is_injectable() {
        let mut calls = 0;
        let mut fill = |buf: &mut [u8]| {
            calls += 1;
            buf.fill(0x5A);
            Ok(())
        };
        assert_eq!(generate_secret(&mut fill).expect("secret"), [0x5A; 16]);
        assert_eq!(calls, 1);

        let mut broken = |_: &mut [u8]| Err(String::from("no entropy"));
        assert!(matches!(
            generate_secret(&mut broken),
            Err(LoginError::Crypto(_))
        ));

        // the real source produces 16 bytes that are not all equal
        let secret = generate_secret(&mut system_fill).expect("system entropy");
        assert!(secret.iter().any(|b| *b != secret[0]));
    }

    #[test]
    fn login_reports_transport_failure_without_auth() {
        // 127.0.0.1:1 is never a Cosmetica auth server; this only exercises the error path and
        // never sends an access token anywhere.
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(std::time::Duration::from_millis(250))
            .timeout(std::time::Duration::from_millis(250))
            .build();
        let input = LoginInput {
            access_token: String::from("not-a-real-token"),
            uuid: String::from("069a79f444e94726a5befca90e38aaf5"),
            username: String::from("Notch"),
            use_cloud_settings: false,
            modpack_id: None,
        };
        match login(&agent, "http://127.0.0.1:1", &input) {
            Err(LoginError::Transport(_)) | Err(LoginError::AuthServer(_)) => {}
            other => panic!("expected a transport/auth-server error, got {other:?}"),
        }
    }

    #[test]
    fn jwt_subject_extraction() {
        let payload =
            URL_SAFE_NO_PAD.encode(br#"{"sub":"8ea1da2f-0efa-4044-9e6f-4a3bf4e8a9a5","exp":1}"#);
        let jwt = format!("eyJhbGciOiJIUzI1NiJ9.{payload}.sig");
        assert_eq!(
            jwt_subject(&jwt).as_deref(),
            Some("8ea1da2f-0efa-4044-9e6f-4a3bf4e8a9a5")
        );

        // padded base64url is tolerated too
        let padded = URL_SAFE.encode(br#"{"sub":"abc"}"#);
        assert_eq!(
            jwt_subject(&format!("a.{padded}.c")).as_deref(),
            Some("abc")
        );

        assert_eq!(jwt_subject("not-a-jwt"), None);
        assert_eq!(jwt_subject("a.!!!.c"), None);
        assert_eq!(jwt_subject("a.e30.c"), None); // {} has no sub
        assert_eq!(jwt_subject(""), None);
    }

    #[test]
    fn truncation_never_splits_a_char() {
        let text = "é".repeat(400); // 800 bytes
        let out = truncate(&text);
        assert!(out.len() <= MAX_ERR_BODY + '…'.len_utf8());
        assert!(out.ends_with('…'));
        assert_eq!(truncate("  short  "), "short");
    }
}
