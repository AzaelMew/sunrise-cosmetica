//! Interop probe (not part of the port): encrypt the two login blobs with the crate's
//! RSA/OAEP-SHA1 code so `interop/OaepProbe.java` can decrypt them with
//! `Cipher.getInstance("RSA/ECB/OAEPPadding")`, i.e. exactly what the Java client uses
//! (`CosmeticaSession.java:615-633`).
//!
//! stdin: one line, base64 X.509 SubjectPublicKeyInfo. stdout: `<secret_b64> <token_b64>`.
//! Run it through `interop/run_interop.py`.

use std::io::BufRead;

use base64::Engine as _;
use cosmetica_auth_work::auth::encrypt_credentials;

const SECRET: [u8; 16] = [
    0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF,
];

fn main() {
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .expect("read the public key line from stdin");
    let der = base64::engine::general_purpose::STANDARD
        .decode(line.trim())
        .expect("public key is base64");

    let token = "0123456789abcdef";
    let (secret_b64, token_b64) =
        encrypt_credentials(&der, &SECRET, token).expect("RSA/OAEP encryption");

    println!("{secret_b64} {token_b64}");

    // What the Java side must print back, for the runner to diff.
    let secret_hex: String = SECRET.iter().map(|b| format!("{b:02x}")).collect();
    let token_hex: String = token.bytes().map(|b| format!("{b:02x}")).collect();
    eprintln!("expect 0x{secret_hex}");
    eprintln!("expect 0x{token_hex}");
}
