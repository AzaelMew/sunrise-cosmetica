#!/usr/bin/env python3
"""Drive OaepProbe.java + examples/oaep_interop.rs and compare the decrypted plaintexts.

Java generates a throwaway RSA keypair, the Rust example encrypts the 16-byte login secret and the
ASCII verify token with the crate's RSA/OAEP-SHA1 code, and Java decrypts them with
`Cipher.getInstance("RSA/ECB/OAEPPadding")` — the exact cipher name CosmeticaSession uses
(CosmeticaSession.java:623). A pass means the Rust OAEP parameters match Java's.

Run from the crate root:  python3 interop/run_interop.py
Requires javac/java on PATH; builds the example with plain `cargo build --example`.
"""

import os
import pathlib
import shutil
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent


def main() -> int:
    work = pathlib.Path(tempfile.mkdtemp(prefix="oaep-interop-"))
    try:
        subprocess.run(
            ["javac", "-d", str(work), str(ROOT / "interop" / "OaepProbe.java")],
            check=True,
        )

        example = ROOT / "target" / "debug" / "examples" / "oaep_interop"
        if not example.exists():
            subprocess.run(
                ["cargo", "build", "--example", "oaep_interop"],
                cwd=ROOT,
                check=True,
                env={**os.environ, "CARGO_BUILD_JOBS": "2"},
            )

        proc = subprocess.Popen(
            ["java", "-cp", str(work), "OaepProbe"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        assert proc.stdin and proc.stdout
        public_key = proc.stdout.readline().strip()
        if not public_key:
            print("java produced no public key", file=sys.stderr)
            return 1
        print(f"java public key: {public_key[:40]}… ({len(public_key)} b64 chars)")

        rust = subprocess.run(
            [str(example)],
            input=public_key + "\n",
            capture_output=True,
            text=True,
            check=True,
        )
        ciphertexts = rust.stdout.strip()
        expected = [line.split("expect ", 1)[1] for line in rust.stderr.splitlines() if "expect " in line]
        assert len(ciphertexts.split()) == 2, ciphertexts

        proc.stdin.write(ciphertexts + "\n")
        proc.stdin.flush()
        decrypted = [line.strip() for line in proc.stdout.read().splitlines()]
        proc.wait(timeout=60)

        print(f"rust ciphertexts: {len(ciphertexts.split()[0])} + {len(ciphertexts.split()[1])} b64 chars")
        print(f"java decrypted secret : {decrypted[0] if decrypted else '<none>'}")
        print(f"expected              : {expected[0]}")
        print(f"java decrypted token  : {decrypted[1] if len(decrypted) > 1 else '<none>'}")
        print(f"expected              : {expected[1]}")

        ok = decrypted[:2] == expected
        print("RESULT:", "PASS" if ok else "FAIL")
        return 0 if ok else 1
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
