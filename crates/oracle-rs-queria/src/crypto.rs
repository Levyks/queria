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
    Oracle12,
}

fn encrypt(verifier: Verifier, key: &[u8], plain: &[u8]) -> Result<Vec<u8>> {
    Ok(match verifier {
        Verifier::Oracle11 => cbc::Encryptor::<Aes192>::new_from_slices(key, &IV)
            .map_err(failed)?
            .encrypt_padded_vec_mut::<Pkcs7>(plain),
        Verifier::Oracle12 => cbc::Encryptor::<Aes256>::new_from_slices(key, &IV)
            .map_err(failed)?
            .encrypt_padded_vec_mut::<Pkcs7>(plain),
    })
}

fn decrypt(verifier: Verifier, key: &[u8], secret: &[u8]) -> Result<Vec<u8>> {
    match verifier {
        Verifier::Oracle11 => cbc::Decryptor::<Aes192>::new_from_slices(key, &IV)
            .map_err(failed)?
            .decrypt_padded_vec_mut::<NoPadding>(secret),
        Verifier::Oracle12 => cbc::Decryptor::<Aes256>::new_from_slices(key, &IV)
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

/// How often a password may be hashed. Fewer times than Oracle's own settings would make it easy
/// to guess, and many more would only keep this computer busy.
const HASHES: std::ops::RangeInclusive<u32> = 4096..=1_000_000;
const KEY_HASHES: std::ops::RangeInclusive<u32> = 3..=1_000_000;

impl Answer {
    pub fn new(challenge: &Challenge, password: &[u8]) -> Result<Self> {
        let allowed = |range: std::ops::RangeInclusive<u32>, count: u32| {
            let message = || format!("the server wants to hash {count} times");
            if range.contains(&count) { Ok(count) } else { Err(failed(message())) }
        };
        let stored = from_hex(&challenge.verifier)?;
        let (verifier, key_size, hash, password_key) = match challenge.verifier_type {
            0xb152 | 0x1b25 => {
                let mut hash = Sha1::new().chain_update(password).chain_update(&stored);
                let mut hash = hash.finalize_reset().to_vec();
                hash.resize(24, 0);
                (Verifier::Oracle11, 24, hash, None)
            }
            0x4815 => {
                let iterations = allowed(HASHES, challenge.password_iterations)?;
                let salt = [&stored[..], b"AUTH_PBKDF2_SPEEDY_KEY"].concat();
                let key = derive(password, &salt, iterations, 64);
                let hash = Sha512::new().chain_update(&key).chain_update(&stored).finalize();
                (Verifier::Oracle12, 32, hash[..32].to_vec(), Some(key))
            }
            other => {
                let message = format!(
                    "the account has a password of a kind that is too old or unknown, {other:#x}; \
                     setting the password again usually helps"
                );
                return Err(failed(message));
            }
        };

        let theirs = decrypt(verifier, &hash, &from_hex(&challenge.session_key)?)?;
        let ours = random(theirs.len())?;
        let mut session_key = hex(&encrypt(verifier, &hash, &ours)?);
        let short = || failed("the server sent a key that is too short");
        // For an old password, the length tells which of two ways the server mixes the keys.
        let key = if verifier == Verifier::Oracle11 && theirs.len() == 48 {
            let mixed: Vec<_> =
                theirs[16..40].iter().zip(&ours[16..]).map(|(a, b)| a ^ b).collect();
            let mut key = Md5::digest(&mixed[..16]).to_vec();
            key.extend_from_slice(&Md5::digest(&mixed[16..]));
            key.truncate(24);
            session_key.truncate(96);
            key
        } else {
            let part = |key: &[u8]| key.get(..key_size).map(hex).ok_or_else(short);
            let both = part(&ours)? + &part(&theirs)?;
            session_key.truncate(64);
            let salt = from_hex(&challenge.salt)?;
            let iterations = allowed(KEY_HASHES, challenge.key_iterations)?;
            derive(both.as_bytes(), &salt, iterations, key_size)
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

    fn challenge(verifier_type: u32, length: usize) -> Challenge {
        Challenge {
            session_key: hex(&vec![5; length]),
            verifier: hex(&[7; 16]),
            verifier_type,
            salt: hex(&[9; 16]),
            password_iterations: 4096,
            key_iterations: 3,
        }
    }

    #[test]
    fn strange_challenges() {
        let start = std::time::Instant::now();
        for (hashes, key_hashes) in [(0, 3), (1, 3), (4096, 0), (u32::MAX, 3), (4096, u32::MAX)] {
            let counts = Challenge {
                password_iterations: hashes,
                key_iterations: key_hashes,
                ..challenge(0x4815, 32)
            };
            let error = Answer::new(&counts, b"tiger").unwrap_err();
            assert!(error.to_string().contains("wants to hash"), "{error}");
        }
        assert!(start.elapsed().as_secs() < 5);
        for length in [0, 16, 31, 47] {
            for kind in [0x1b25, 0x4815] {
                assert!(Answer::new(&challenge(kind, length), b"tiger").is_err());
            }
        }
    }

    #[test]
    fn both_sides_find_the_same_key() {
        for (verifier_type, length) in [(0x1b25, 48), (0x1b25, 32), (0x4815, 32)] {
            let challenge = challenge(verifier_type, length);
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
