//! Proving that both sides know the password, without sending it.

use aes::cipher::block_padding::{NoPadding, Pkcs7};
use aes::cipher::{BlockDecryptMut as _, BlockEncryptMut as _, KeyIvInit as _};
use aes::{Aes192, Aes256};
use md5::{Digest as _, Md5};
use sha1::Sha1;
use sha2::Sha512;

use crate::error::{Error, Result};

const IV: [u8; 16] = [0; 16];

fn failed(what: impl std::fmt::Display) -> Error {
    Error::Authentication(what.to_string())
}

/// How the server keeps the password.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Verifier {
    Oracle11,
    Oracle12 { iterations: u32 },
}

fn encrypt(verifier: Verifier, key: &[u8], plain: &[u8]) -> Result<Vec<u8>> {
    Ok(match verifier {
        Verifier::Oracle11 => cbc::Encryptor::<Aes192>::new_from_slices(key, &IV)
            .map_err(failed)?
            .encrypt_padded_vec_mut::<Pkcs7>(plain),
        Verifier::Oracle12 { .. } => cbc::Encryptor::<Aes256>::new_from_slices(key, &IV)
            .map_err(failed)?
            .encrypt_padded_vec_mut::<Pkcs7>(plain),
    })
}

fn decrypt(verifier: Verifier, key: &[u8], secret: &[u8]) -> Result<Vec<u8>> {
    match verifier {
        Verifier::Oracle11 => cbc::Decryptor::<Aes192>::new_from_slices(key, &IV)
            .map_err(failed)?
            .decrypt_padded_vec_mut::<NoPadding>(secret),
        Verifier::Oracle12 { .. } => cbc::Decryptor::<Aes256>::new_from_slices(key, &IV)
            .map_err(failed)?
            .decrypt_padded_vec_mut::<NoPadding>(secret),
    }
    .map_err(failed)
}

fn derive(password: &[u8], salt: &[u8], iterations: u32, length: usize) -> Vec<u8> {
    let mut key = vec![0; length];
    pbkdf2::pbkdf2_hmac::<Sha512>(password, salt, iterations, &mut key);
    key
}

fn random(length: usize) -> Result<Vec<u8>> {
    let mut bytes = vec![0; length];
    getrandom::fill(&mut bytes).map_err(failed)?;
    Ok(bytes)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}

fn from_hex(text: &str) -> Result<Vec<u8>> {
    let bad = || failed("the server sent a key that isn't hexadecimal");
    let digit = |c: u8| char::from(c).to_digit(16).map(|d| d as u8).ok_or_else(bad);
    let (pairs, rest) = text.as_bytes().as_chunks();
    if !rest.is_empty() {
        return Err(bad());
    }
    pairs.iter().map(|[a, b]| Ok(digit(*a)? << 4 | digit(*b)?)).collect()
}

/// What the server sent first.
#[derive(Debug, Default)]
pub struct Challenge {
    pub session_key: String,
    pub verifier: String,
    pub verifier_type: u32,
    pub salt: String,
    pub password_iterations: u32,
    pub key_iterations: u32,
}

/// What to answer.
#[derive(Debug)]
pub struct Answer {
    pub session_key: String,
    pub password: String,
    /// Lets the server check the password with less work.
    pub speedy_key: Option<String>,
    verifier: Verifier,
    key: Vec<u8>,
}

impl Answer {
    pub fn new(challenge: &Challenge, password: &[u8]) -> Result<Self> {
        let verifier = match challenge.verifier_type {
            0xb152 | 0x1b25 => Verifier::Oracle11,
            0x4815 => Verifier::Oracle12 { iterations: challenge.password_iterations },
            other => {
                let message = format!(
                    "the account has a password of a kind that is too old or unknown, {other:#x}; \
                     setting the password again usually helps"
                );
                return Err(failed(message));
            }
        };
        let stored = from_hex(&challenge.verifier)?;
        let (hash, password_key) = match verifier {
            Verifier::Oracle11 => {
                let mut hash = Sha1::new().chain_update(password).chain_update(&stored);
                let mut hash = hash.finalize_reset().to_vec();
                hash.resize(24, 0);
                (hash, None)
            }
            Verifier::Oracle12 { iterations } => {
                let salt = [&stored[..], b"AUTH_PBKDF2_SPEEDY_KEY"].concat();
                let key = derive(password, &salt, iterations, 64);
                let hash = Sha512::new().chain_update(&key).chain_update(&stored).finalize();
                (hash[..32].to_vec(), Some(key))
            }
        };

        let theirs = decrypt(verifier, &hash, &from_hex(&challenge.session_key)?)?;
        let ours = random(theirs.len())?;
        let mut session_key = hex(&encrypt(verifier, &hash, &ours)?);
        let short = || failed("the server sent a key that is too short");
        let key = match verifier {
            Verifier::Oracle11 => {
                let part = |key: &[u8]| key.get(16..40).map(<[u8]>::to_vec).ok_or_else(short);
                let mixed: Vec<_> =
                    part(&theirs)?.iter().zip(part(&ours)?).map(|(a, b)| a ^ b).collect();
                let mut key = Md5::digest(&mixed[..16]).to_vec();
                key.extend_from_slice(&Md5::digest(&mixed[16..]));
                key.truncate(24);
                session_key.truncate(96);
                key
            }
            Verifier::Oracle12 { .. } => {
                let part = |key: &[u8]| key.get(..32).map(hex).ok_or_else(short);
                let both = part(&ours)? + &part(&theirs)?;
                session_key.truncate(64);
                let salt = from_hex(&challenge.salt)?;
                derive(both.as_bytes(), &salt, challenge.key_iterations, 32)
            }
        };
        let salted = |secret: &[u8]| Ok::<_, Error>([&random(16)?, secret].concat());
        let password = hex(&encrypt(verifier, &key, &salted(password)?)?);
        let speedy_key = match password_key {
            Some(secret) => {
                let mut speedy = hex(&encrypt(verifier, &key, &salted(&secret)?)?);
                speedy.truncate(160);
                Some(speedy)
            }
            None => None,
        };
        Ok(Answer { session_key, password, speedy_key, verifier, key })
    }

    /// Checks that the server knows the password too.
    pub fn check(&self, response: &str) -> Result<()> {
        let plain = decrypt(self.verifier, &self.key, &from_hex(response)?)?;
        match plain.get(16..32) {
            Some(b"SERVER_TO_CLIENT") => Ok(()),
            _ => Err(failed("the server doesn't know the password either")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_find_the_same_key() {
        for (verifier_type, length) in [(0x1b25, 48), (0x4815, 32)] {
            let challenge = Challenge {
                session_key: hex(&vec![5; length]),
                verifier: hex(&[7; 16]),
                verifier_type,
                salt: hex(&[9; 16]),
                password_iterations: 10,
                key_iterations: 3,
            };
            let answer = Answer::new(&challenge, b"tiger").unwrap();
            let password = from_hex(&answer.password).unwrap();
            let password = decrypt(answer.verifier, &answer.key, &password).unwrap();
            assert_eq!(password[16..21], *b"tiger");
            let proof = [&[1; 16][..], b"SERVER_TO_CLIENT"].concat();
            let proof = hex(&encrypt(answer.verifier, &answer.key, &proof).unwrap());
            answer.check(&proof).unwrap();
            assert!(answer.check(&hex(&[0; 32])).is_err());
        }
    }

    #[test]
    fn unknown_passwords_are_explained() {
        let error = Answer::new(&Challenge::default(), b"x").unwrap_err();
        assert!(error.to_string().contains("setting the password again"), "{error}");
        assert!(from_hex("0").is_err() && from_hex("0x").is_err());
    }
}
