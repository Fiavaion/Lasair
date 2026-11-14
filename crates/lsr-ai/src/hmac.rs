//! HMAC-SHA-256 (RFC 2104) over the workspace's `sha2`, and the proofs of
//! the AI Host handshake (`docs/ai-host-protocol.md`, PRD A78).
//!
//! Each side proves it knows the session token without sending it: the host
//! answers `session.hello` with `HMAC(token, "lsr-host" || client_nonce ||
//! host_nonce)`, the engine sends `HMAC(token, "lsr-client" || client_nonce
//! || host_nonce)` in `session.open`. Both nonces are fresh from the OS, so
//! a recorded exchange cannot be replayed, and the labels differ, so one
//! side's proof cannot be reflected back as the other's.

use sha2::{Digest, Sha256};

const BLOCK: usize = 64;
/// Bytes in a handshake nonce.
pub const NONCE_LEN: usize = 16;
/// Label of the host's proof.
pub const HOST_LABEL: &[u8] = b"lsr-host";
/// Label of the engine's proof.
pub const CLIENT_LABEL: &[u8] = b"lsr-client";

/// HMAC-SHA-256 of `msg` under `key` (RFC 2104).
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut block = [0u8; BLOCK];
    if key.len() > BLOCK {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let pad = |byte: u8| block.map(|b| b ^ byte);
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(msg)
        .finalize();
    Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize()
        .into()
}

/// A handshake proof: `HMAC(token, label || client_nonce || host_nonce)`.
pub fn proof(
    token: &str,
    label: &[u8],
    client_nonce: &[u8; NONCE_LEN],
    host_nonce: &[u8; NONCE_LEN],
) -> [u8; 32] {
    let mut msg = Vec::with_capacity(label.len() + 2 * NONCE_LEN);
    msg.extend_from_slice(label);
    msg.extend_from_slice(client_nonce);
    msg.extend_from_slice(host_nonce);
    hmac_sha256(token.as_bytes(), &msg)
}

/// Whether `a` and `b` are equal, in time that depends only on their lengths.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A fresh nonce from the operating system's random source.
pub fn nonce() -> std::io::Result<[u8; NONCE_LEN]> {
    let mut n = [0u8; NONCE_LEN];
    getrandom::fill(&mut n).map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(n)
}

/// Lower-case hex.
pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Exactly `N` bytes from hex (either case), or `None`.
pub fn from_hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let s = s.as_bytes();
    if s.len() != 2 * N {
        return None;
    }
    let digit = |c: u8| (c as char).to_digit(16);
    let mut out = [0u8; N];
    for (o, pair) in out.iter_mut().zip(s.chunks_exact(2)) {
        *o = (digit(pair[0])? * 16 + digit(pair[1])?) as u8;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        s.as_bytes()
            .chunks_exact(2)
            .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap())
            .collect()
    }

    /// RFC 4231 test cases 1–4, 6 and 7 (case 5 is a truncated output).
    #[test]
    fn rfc4231_vectors() {
        let cases: [(Vec<u8>, Vec<u8>, &str); 6] = [
            (
                vec![0x0b; 20],
                b"Hi There".to_vec(),
                "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7",
            ),
            (
                b"Jefe".to_vec(),
                b"what do ya want for nothing?".to_vec(),
                "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
            ),
            (
                vec![0xaa; 20],
                vec![0xdd; 50],
                "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe",
            ),
            (
                unhex("0102030405060708090a0b0c0d0e0f10111213141516171819"),
                vec![0xcd; 50],
                "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b",
            ),
            (
                vec![0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First".to_vec(),
                "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54",
            ),
            (
                vec![0xaa; 131],
                b"This is a test using a larger than block-size key and a larger than block-size data. The key needs to be hashed before being used by the HMAC algorithm.".to_vec(),
                "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2",
            ),
        ];
        for (i, (key, msg, want)) in cases.iter().enumerate() {
            assert_eq!(to_hex(&hmac_sha256(key, msg)), *want, "case {i}");
        }
    }

    #[test]
    fn proofs_differ_by_label_and_nonce() {
        let (c, h) = ([1u8; NONCE_LEN], [2u8; NONCE_LEN]);
        let host = proof("t", HOST_LABEL, &c, &h);
        assert_ne!(host, proof("t", CLIENT_LABEL, &c, &h));
        assert_ne!(host, proof("t", HOST_LABEL, &c, &[3u8; NONCE_LEN]));
        assert_ne!(host, proof("u", HOST_LABEL, &c, &h));
        assert!(ct_eq(&host, &proof("t", HOST_LABEL, &c, &h)));
        assert!(!ct_eq(&host, &host[..31]));
    }

    #[test]
    fn hex_round_trips_and_rejects_bad_input() {
        let n = nonce().unwrap();
        assert_eq!(from_hex::<NONCE_LEN>(&to_hex(&n)), Some(n));
        assert_eq!(from_hex::<2>("ABcd"), Some([0xab, 0xcd]));
        assert_eq!(from_hex::<2>("abc"), None);
        assert_eq!(from_hex::<2>("abcg"), None);
        assert_eq!(from_hex::<2>("+1ab"), None);
        assert_ne!(nonce().unwrap(), nonce().unwrap());
    }
}
