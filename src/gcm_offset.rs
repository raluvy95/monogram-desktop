#![allow(dead_code)]

use openssl::symm::{Cipher, Crypter, Mode};
use std::sync::atomic::{AtomicBool, Ordering};
use zeroize::Zeroize;

const DISCARD_CHUNK: usize = 64 * 1024;

/// Plaintext of `ciphertext`, which starts at byte `offset` of an AES-256-GCM file encrypted
/// with `key` (32 bytes) and `iv` (12 or 16 bytes). The tag is NOT checked: the caller must
/// authenticate the whole file before trusting it. The caller zeroizes the result.
pub fn decrypt_at(
    key: &[u8],
    iv: &[u8],
    offset: u64,
    ciphertext: &[u8],
    cancel: &AtomicBool,
) -> Result<Vec<u8>, &'static str> {
    const ERROR: &str = "File decryption unavailable";
    if key.len() != 32 || !(iv.len() == 12 || iv.len() == 16) {
        return Err(ERROR);
    }
    let mut crypter =
        Crypter::new(Cipher::aes_256_gcm(), Mode::Decrypt, key, Some(iv)).map_err(|_| ERROR)?;

    // Feed the keystream for the bytes before `offset` and throw the output away.
    let mut remaining = offset;
    while remaining > 0 {
        if cancel.load(Ordering::Acquire) {
            return Err("Cancelled");
        }
        let chunk = remaining.min(DISCARD_CHUNK as u64) as usize;
        let input = vec![0u8; chunk];
        let mut discard = vec![0u8; chunk + 16];
        let result = crypter.update(&input, &mut discard);
        discard.zeroize();
        result.map_err(|_| ERROR)?;
        remaining -= chunk as u64;
    }

    let mut output = vec![0u8; ciphertext.len() + 16];
    let written = match crypter.update(ciphertext, &mut output) {
        Ok(written) => written,
        Err(_) => {
            output.zeroize();
            return Err(ERROR);
        }
    };
    output.truncate(written);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use openssl::symm::encrypt_aead;

    const LEN: usize = 200 * 1024;

    fn pseudo_random(len: usize, seed: u64) -> Vec<u8> {
        let mut state = seed;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 24) as u8
            })
            .collect()
    }

    fn encrypt(key: &[u8], iv: &[u8], plain: &[u8]) -> Vec<u8> {
        let mut tag = [0u8; 16];
        encrypt_aead(Cipher::aes_256_gcm(), key, Some(iv), &[], plain, &mut tag)
            .expect("encrypt")
    }

    fn check_iv(iv: &[u8]) {
        let key = pseudo_random(32, 7);
        let plain = pseudo_random(LEN, 42);
        let cipher = encrypt(&key, iv, &plain);
        let flag = AtomicBool::new(false);
        for off in [0usize, 1, 15, 16, 17, 65_535, 65_536, 100_003] {
            let got = decrypt_at(&key, iv, off as u64, &cipher[off..], &flag).unwrap();
            assert_eq!(got, plain[off..], "offset {off}, iv len {}", iv.len());
        }
        let got = decrypt_at(&key, iv, 1000, &cipher[1000..1037], &flag).unwrap();
        assert_eq!(got, plain[1000..1037]);
    }

    #[test]
    fn decrypts_at_offsets_with_12_byte_iv() {
        check_iv(&pseudo_random(12, 1));
    }

    #[test]
    fn decrypts_at_offsets_with_16_byte_iv() {
        check_iv(&pseudo_random(16, 2));
    }

    #[test]
    fn cancel_with_offset_returns_cancelled() {
        let key = pseudo_random(32, 7);
        let iv = pseudo_random(12, 1);
        let cipher = encrypt(&key, &iv, &pseudo_random(LEN, 42));
        let flag = AtomicBool::new(true);
        assert_eq!(
            decrypt_at(&key, &iv, 17, &cipher[17..], &flag),
            Err("Cancelled")
        );
    }

    #[test]
    fn rejects_10_byte_iv() {
        let key = pseudo_random(32, 7);
        let flag = AtomicBool::new(false);
        assert_eq!(
            decrypt_at(&key, &[0u8; 10], 0, &[1, 2, 3], &flag),
            Err("File decryption unavailable")
        );
    }
}
