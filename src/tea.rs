//! Standard 32-round TEA (Tiny Encryption Algorithm) in ECB mode
//! over 8-byte little-endian blocks, matching `Ulanzi_Studio.dll` v3.1.3.

pub const FRAME_LEN: usize = 64;

const DELTA: u32 = 0x9E37_79B9;
const SUM_INIT_DECRYPT: u32 = 0xC6EF_3720; // DELTA.wrapping_mul(32)
const ROUNDS: usize = 32;

/// Key bytes: `ca ba a5 ca 6d 8a 2a bc ba 9e 5a ca ca 8b b8 9b`
pub const TEA_KEY: [u32; 4] = [0xCAA5_BACA, 0xBC2A_8A6D, 0xCA5A_9EBA, 0x9BB8_8BCA];

pub fn encrypt_block(block: &mut [u8; 8]) {
    let mut v0 = u32::from_le_bytes([block[0], block[1], block[2], block[3]]);
    let mut v1 = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
    let [k0, k1, k2, k3] = TEA_KEY;
    let mut sum: u32 = 0;

    for _ in 0..ROUNDS {
        sum = sum.wrapping_add(DELTA);
        v0 = v0.wrapping_add(
            ((v1 << 4).wrapping_add(k0))
                ^ v1.wrapping_add(sum)
                ^ ((v1 >> 5).wrapping_add(k1)),
        );
        v1 = v1.wrapping_add(
            ((v0 << 4).wrapping_add(k2))
                ^ v0.wrapping_add(sum)
                ^ ((v0 >> 5).wrapping_add(k3)),
        );
    }

    block[0..4].copy_from_slice(&v0.to_le_bytes());
    block[4..8].copy_from_slice(&v1.to_le_bytes());
}

pub fn decrypt_block(block: &mut [u8; 8]) {
    let mut v0 = u32::from_le_bytes([block[0], block[1], block[2], block[3]]);
    let mut v1 = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
    let [k0, k1, k2, k3] = TEA_KEY;
    let mut sum: u32 = SUM_INIT_DECRYPT;

    for _ in 0..ROUNDS {
        v1 = v1.wrapping_sub(
            ((v0 << 4).wrapping_add(k2))
                ^ v0.wrapping_add(sum)
                ^ ((v0 >> 5).wrapping_add(k3)),
        );
        v0 = v0.wrapping_sub(
            ((v1 << 4).wrapping_add(k0))
                ^ v1.wrapping_add(sum)
                ^ ((v1 >> 5).wrapping_add(k1)),
        );
        sum = sum.wrapping_sub(DELTA);
    }

    block[0..4].copy_from_slice(&v0.to_le_bytes());
    block[4..8].copy_from_slice(&v1.to_le_bytes());
}

/// Encrypts all 64 bytes (8 blocks) in place.
pub fn encrypt_frame(frame: &mut [u8; FRAME_LEN]) {
    for chunk in frame.chunks_exact_mut(8) {
        let block: &mut [u8; 8] = chunk.try_into().expect("8-byte chunk");
        encrypt_block(block);
    }
}

/// Decrypts all 64 bytes (8 blocks) in place.
pub fn decrypt_frame(frame: &mut [u8; FRAME_LEN]) {
    for chunk in frame.chunks_exact_mut(8) {
        let block: &mut [u8; 8] = chunk.try_into().expect("8-byte chunk");
        decrypt_block(block);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_matches_raw_bytes() {
        let raw = [
            0xCA, 0xBA, 0xA5, 0xCA, 0x6D, 0x8A, 0x2A, 0xBC, 0xBA, 0x9E, 0x5A, 0xCA, 0xCA, 0x8B,
            0xB8, 0x9B,
        ];
        let mut out = [0u8; 16];
        for (i, word) in TEA_KEY.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_le_bytes());
        }
        assert_eq!(out, raw);
    }

    #[test]
    fn encrypt_decrypt_single_block_vector() {
        // Compute reference independently with explicit formula
        let plain = [0x01u8, 0x04, 0x04, 0x01, 0x00, 0x00, 0x00, 0x00];
        let mut buf = plain;
        encrypt_block(&mut buf);
        assert_ne!(buf, plain);

        // Verify against independent 32-round TEA decrypt
        let mut v0 = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let mut v1 = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let mut sum = 0x9E37_79B9u32.wrapping_mul(32);
        for _ in 0..32 {
            v1 = v1.wrapping_sub(
                v0.wrapping_shl(4).wrapping_add(TEA_KEY[2])
                    ^ v0.wrapping_add(sum)
                    ^ v0.wrapping_shr(5).wrapping_add(TEA_KEY[3]),
            );
            v0 = v0.wrapping_sub(
                v1.wrapping_shl(4).wrapping_add(TEA_KEY[0])
                    ^ v1.wrapping_add(sum)
                    ^ v1.wrapping_shr(5).wrapping_add(TEA_KEY[1]),
            );
            sum = sum.wrapping_sub(0x9E37_79B9);
        }
        assert_eq!(v0.to_le_bytes(), plain[0..4]);
        assert_eq!(v1.to_le_bytes(), plain[4..8]);

        decrypt_block(&mut buf);
        assert_eq!(buf, plain);
    }

    #[test]
    fn encrypt_decrypt_full_frame_roundtrip() {
        let mut original = [0u8; FRAME_LEN];
        for (i, b) in original.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(7).wrapping_add(0x13);
        }
        let mut buf = original;
        encrypt_frame(&mut buf);
        assert_ne!(buf, original);
        // ECB property: identical plaintext blocks produce identical ciphertext blocks
        let mut zeroes = [0u8; FRAME_LEN];
        encrypt_frame(&mut zeroes);
        assert_eq!(&zeroes[0..8], &zeroes[56..64]);

        decrypt_frame(&mut buf);
        assert_eq!(buf, original);
    }
}
