import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.security.KeyPair;
import java.security.KeyPairGenerator;
import java.security.PublicKey;
import java.security.interfaces.RSAPublicKey;
import java.util.Base64;
import javax.crypto.Cipher;

/**
 * Interop probe for the RSA/OAEP parameters used by CosmeticaSession.login
 * (CosmeticaSession.java:615-633): generate a throwaway keypair, hand the X.509
 * SubjectPublicKeyInfo to the Rust side on stdout, then decrypt what it sends back with
 * Cipher.getInstance("RSA/ECB/OAEPPadding") exactly as the Java client does.
 *
 * Not part of the Rust crate; run by hand (see README.md in this directory).
 */
public final class OaepProbe {
	public static void main(String[] args) throws Exception {
		KeyPairGenerator generator = KeyPairGenerator.getInstance("RSA");
		generator.initialize(1024);
		KeyPair pair = generator.generateKeyPair();
		PublicKey publicKey = pair.getPublic();
		System.out.println(Base64.getEncoder().encodeToString(publicKey.getEncoded()));
		System.out.flush();

		BufferedReader in = new BufferedReader(new InputStreamReader(System.in));
		String line = in.readLine();
		if (line == null) {
			throw new IllegalStateException("no ciphertext on stdin");
		}

		String[] parts = line.trim().split(" ");
		if (parts.length != 2) {
			throw new IllegalStateException("expected two base64 ciphertexts, got " + parts.length);
		}

		Cipher cipher = Cipher.getInstance("RSA/ECB/OAEPPadding");
		cipher.init(Cipher.DECRYPT_MODE, pair.getPrivate());

		for (String part : parts) {
			byte[] plain = cipher.doFinal(Base64.getDecoder().decode(part));
			System.out.println(hex(plain));
		}
		System.out.println("modulusBits=" + ((RSAPublicKey) publicKey).getModulus().bitLength());
	}

	private static String hex(byte[] bytes) {
		StringBuilder out = new StringBuilder(bytes.length * 2 + 2);
		out.append("0x");
		for (byte b : bytes) {
			out.append(String.format("%02x", b));
		}
		return out.toString();
	}
}
