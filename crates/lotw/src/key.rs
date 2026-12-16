//! Private keys as TQSL stores them (PEM written by OpenSSL, with or without a password) and
//! the signature LoTW checks: RSA PKCS #1 v1.5 over SHA-1, base64 in OpenSSL's 64-column lines.

use crate::cert::{pem_blocks, pem_body};
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey};
use rsa::PrivateKey;
use zeroize::Zeroizing;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    /// The key is encrypted and needs its password.
    NeedsPassword,
    WrongPassword,
    Unreadable(String),
}

impl std::fmt::Display for KeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeyError::NeedsPassword => write!(f, "the private key needs its password"),
            KeyError::WrongPassword => write!(f, "wrong password for the private key"),
            KeyError::Unreadable(why) => write!(f, "the private key can't be read ({why})"),
        }
    }
}

/// Whether a stored key PEM is password-protected.
pub fn is_encrypted(pem: &str) -> bool {
    pem.contains("BEGIN ENCRYPTED PRIVATE KEY") || pem.contains("Proc-Type: 4,ENCRYPTED")
}

/// Reads a key in any form TQSL has written: PKCS #8 (plain, or encrypted with PBES2 or PBES1),
/// or OpenSSL's older "traditional" PEM, plain or with a DEK-Info header.
pub fn decode(pem: &str, password: Option<&str>) -> Result<PrivateKey, KeyError> {
    let unreadable = |e: &dyn std::fmt::Display| KeyError::Unreadable(e.to_string());
    if let Some(der) = pem_blocks(pem, "PRIVATE KEY").into_iter().next() {
        let der = Zeroizing::new(der);
        return PrivateKey::from_pkcs8_der(&der).map_err(|e| unreadable(&e));
    }
    if let Some(der) = pem_blocks(pem, "ENCRYPTED PRIVATE KEY").into_iter().next() {
        let Some(password) = password.filter(|p| !p.is_empty()) else { return Err(KeyError::NeedsPassword) };
        return PrivateKey::from_pkcs8_encrypted_der(&der, password).map_err(|_| KeyError::WrongPassword);
    }
    if pem.contains("BEGIN RSA PRIVATE KEY") {
        return decode_traditional(pem, password);
    }
    Err(KeyError::Unreadable("no private key found".into()))
}

/// OpenSSL's traditional format: PKCS #1, optionally encrypted with a key derived from the
/// password by EVP_BytesToKey (MD5, one round, the IV's first 8 bytes as salt).
fn decode_traditional(pem: &str, password: Option<&str>) -> Result<PrivateKey, KeyError> {
    let start = pem.find("-----BEGIN RSA PRIVATE KEY-----").ok_or(KeyError::Unreadable("no private key found".into()))?;
    let body = &pem[start + 31..];
    let end = body.find("-----END RSA PRIVATE KEY-----").ok_or(KeyError::Unreadable("truncated key".into()))?;
    let body = &body[..end];
    let mut dek: Option<(String, Vec<u8>)> = None;
    let mut b64 = String::new();
    for line in body.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("DEK-Info:") {
            let (alg, iv) = v.trim().split_once(',').ok_or(KeyError::Unreadable("bad DEK-Info".into()))?;
            let iv = hex(iv.trim()).ok_or(KeyError::Unreadable("bad DEK-Info".into()))?;
            dek = Some((alg.trim().to_uppercase(), iv));
        } else if !line.contains(':') {
            b64.push_str(line);
        }
    }
    use base64::Engine;
    let data = base64::engine::general_purpose::STANDARD.decode(b64).map_err(|e| KeyError::Unreadable(e.to_string()))?;
    let der = match dek {
        None => Zeroizing::new(data),
        Some((alg, iv)) => {
            let Some(password) = password.filter(|p| !p.is_empty()) else { return Err(KeyError::NeedsPassword) };
            Zeroizing::new(legacy_decrypt(&alg, &iv, password.as_bytes(), &data)?)
        }
    };
    PrivateKey::from_pkcs1_der(&der).map_err(|_| KeyError::WrongPassword)
}

fn hex(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if !b.len().is_multiple_of(2) || !b.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    b.chunks(2).map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok()).collect()
}

fn bytes_to_key(password: &[u8], salt: &[u8], len: usize) -> Zeroizing<Vec<u8>> {
    use md5::{Digest, Md5};
    let mut out = Zeroizing::new(Vec::new());
    let mut prev: Vec<u8> = Vec::new();
    while out.len() < len {
        let mut h = Md5::new();
        h.update(&prev);
        h.update(password);
        h.update(salt);
        prev = h.finalize().to_vec();
        out.extend_from_slice(&prev);
    }
    out.truncate(len);
    out
}

fn legacy_decrypt(alg: &str, iv: &[u8], password: &[u8], data: &[u8]) -> Result<Vec<u8>, KeyError> {
    use cbc::cipher::{block_padding::Pkcs7, BlockModeDecrypt, KeyIvInit};
    let salt = iv.get(..8).ok_or(KeyError::Unreadable("bad DEK-Info".into()))?;
    let fail = |_| KeyError::WrongPassword;
    macro_rules! run {
        ($cipher:ty, $klen:expr) => {{
            let key = bytes_to_key(password, salt, $klen);
            cbc::Decryptor::<$cipher>::new_from_slices(&key, iv)
                .map_err(|_| KeyError::Unreadable("bad DEK-Info".into()))?
                .decrypt_padded_vec::<Pkcs7>(data)
                .map_err(fail)
        }};
    }
    match alg {
        "DES-EDE3-CBC" => run!(des::TdesEde3, 24),
        "DES-CBC" => run!(des::Des, 8),
        "AES-128-CBC" => run!(aes::Aes128, 16),
        "AES-192-CBC" => run!(aes::Aes192, 24),
        "AES-256-CBC" => run!(aes::Aes256, 32),
        other => Err(KeyError::Unreadable(format!("unsupported cipher {other}"))),
    }
}

/// The SubjectPublicKeyInfo of a key, to match it to its certificate.
pub fn public_key_der(key: &PrivateKey) -> Vec<u8> {
    key.to_public_key().to_public_key_der().map(|d| d.as_bytes().to_vec()).unwrap_or_default()
}

/// A PEM to store: PKCS #8, encrypted with PBES2 (scrypt with log_n 14, r 8, p 1, and
/// AES-256-CBC, the pkcs8 crate's default) when a password is given, else plain (as TQSL
/// stores keys whose owner chose no password). Only QSO Studio reads this file; the .p12
/// backup for TQSL uses PBKDF2 instead.
pub fn encode(key: &PrivateKey, password: Option<&str>) -> Result<Zeroizing<String>, String> {
    let (label, der) = match password.filter(|p| !p.is_empty()) {
        Some(pw) => ("ENCRYPTED PRIVATE KEY", key.to_pkcs8_encrypted_der(pw).map_err(|e| e.to_string())?),
        None => ("PRIVATE KEY", key.to_pkcs8_der().map_err(|e| e.to_string())?),
    };
    Ok(Zeroizing::new(format!("-----BEGIN {label}-----\n{}-----END {label}-----\n", pem_body(der.as_bytes()))))
}

/// TQSL's signature: SHA-1, RSA PKCS #1 v1.5, base64 in 64-column lines ending in a newline.
pub fn sign(key: &PrivateKey, data: &[u8]) -> Result<String, String> {
    use rsa::signature::Signer;
    let signer = rsa::pkcs1v15::SigningKey::<sha1::Sha1>::new(key.clone());
    let sig: rsa::pkcs1v15::Signature = signer.try_sign(data).map_err(|e| format!("signing failed ({e})"))?;
    Ok(pem_body(&Box::<[u8]>::from(sig)))
}

/// SHA-256 RSA PKCS #1 v1.5, raw bytes (certificate requests).
pub fn sign_sha256(key: &PrivateKey, data: &[u8]) -> Result<Vec<u8>, String> {
    use rsa::signature::Signer;
    let signer = rsa::pkcs1v15::SigningKey::<sha2::Sha256>::new(key.clone());
    let sig: rsa::pkcs1v15::Signature = signer.try_sign(data).map_err(|e| format!("signing failed ({e})"))?;
    Ok(Box::<[u8]>::from(sig).into_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATA: &str = "5FN31PR8HARTFORDCT20MW9XYZ14.076740FT82026-12-1422:49:44Z";

    #[test]
    fn odd_dek_info_is_unreadable_not_a_panic() {
        assert_eq!(hex("0A0b"), Some(vec![10, 11]));
        assert_eq!(hex("é0"), None);
        assert_eq!(hex("0g"), None);
        let pem = "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: DES-EDE3-CBC,ééééééééé\n\nAAAA\n-----END RSA PRIVATE KEY-----\n";
        assert!(decode(pem, Some("x")).is_err());
    }

    #[test]
    fn signature_matches_openssl() {
        // fixtures/sig-openssl.b64 is `openssl dgst -sha1 -sign key-plain.pem` over DATA,
        // base64-encoded by OpenSSL. RSA PKCS #1 v1.5 is deterministic, so ours must match.
        let key = decode(include_str!("../tests/fixtures/key-plain.pem"), None).unwrap();
        let sig = sign(&key, DATA.as_bytes()).unwrap();
        assert_eq!(sig, include_str!("../tests/fixtures/sig-openssl.b64"));
        assert_eq!(sig.len(), 175);
        assert!(sig.ends_with('\n') && sig.lines().next().unwrap().len() == 64);
    }

    #[test]
    fn signature_verifies_with_the_certificate() {
        use base64::Engine;
        use rsa::signature::Verifier;
        let cert = &crate::cert::Cert::all_from_pem(include_str!("../tests/fixtures/user.pem"))[0];
        let key = decode(include_str!("../tests/fixtures/key-plain.pem"), None).unwrap();
        assert_eq!(public_key_der(&key), cert.public_key);
        let sig = sign(&key, DATA.as_bytes()).unwrap();
        let raw = base64::engine::general_purpose::STANDARD.decode(sig.replace('\n', "")).unwrap();
        use rsa::pkcs8::DecodePublicKey;
        let public = rsa::PublicKey::from_public_key_der(&cert.public_key).unwrap();
        let verifier = rsa::pkcs1v15::VerifyingKey::<sha1::Sha1>::new(public);
        let s = rsa::pkcs1v15::Signature::try_from(raw.as_slice()).unwrap();
        verifier.verify(DATA.as_bytes(), &s).unwrap();
        assert!(verifier.verify(b"5FN31PR8HARTFORDCT20MW9XYZ", &s).is_err());
    }

    #[test]
    fn reads_every_key_format() {
        let plain = decode(include_str!("../tests/fixtures/key-plain.pem"), None).unwrap();
        for (name, pem) in [
            ("pbes2-aes", include_str!("../tests/fixtures/key-pbes2-aes.pem")),
            ("pbes2-3des-sha1", include_str!("../tests/fixtures/key-pbes2-3des-sha1.pem")),
            ("legacy-3des", include_str!("../tests/fixtures/key-legacy-3des.pem")),
            ("legacy-aes", include_str!("../tests/fixtures/key-legacy-aes.pem")),
        ] {
            assert!(is_encrypted(pem), "{name}");
            assert_eq!(decode(pem, None).unwrap_err(), KeyError::NeedsPassword, "{name}");
            assert_eq!(decode(pem, Some("wrong-pass")).unwrap_err(), KeyError::WrongPassword, "{name}");
            assert_eq!(decode(pem, Some("test-pass")).unwrap(), plain, "{name}");
        }
        assert!(!is_encrypted(include_str!("../tests/fixtures/key-plain.pem")));
        assert!(matches!(decode("nothing", None), Err(KeyError::Unreadable(_))));
    }

    #[test]
    fn stores_keys_and_reads_them_back() {
        let key = decode(include_str!("../tests/fixtures/key-plain.pem"), None).unwrap();
        let locked = encode(&key, Some("new-pass")).unwrap();
        assert!(is_encrypted(&locked));
        assert_eq!(decode(&locked, Some("new-pass")).unwrap(), key);
        let open = encode(&key, None).unwrap();
        assert_eq!(decode(&open, None).unwrap(), key);
    }
}
