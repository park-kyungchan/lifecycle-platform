//! The client side of SCRAM-SHA-256 (RFC 5802, RFC 7677) without channel
//! binding, with HMAC-SHA-256, `Hi` and base64 written on `sha2`
//! (`specs/ont/store-pg.md` R3).
use sha2::{Digest, Sha256};

/// The most iterations a server may ask for; more is refused.
pub const MAX_ITERATIONS: u32 = 1_000_000;
const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// HMAC-SHA-256 (RFC 2104).
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let pad = |x: u8| block.map(|b| b ^ x);
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(data)
        .finalize();
    Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize()
        .into()
}

/// `Hi(password, salt, i)` of RFC 5802 (PBKDF2 with HMAC-SHA-256, one block).
pub fn hi(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut u = hmac_sha256(password, &[salt, &1u32.to_be_bytes()].concat());
    let mut out = u;
    for _ in 1..iterations {
        u = hmac_sha256(password, &u);
        out.iter_mut().zip(u).for_each(|(o, x)| *o ^= x);
    }
    out
}

/// Standard base64 with padding.
pub fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(B64[((n >> (18 - 6 * i)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Standard base64 with padding; `None` for any other text.
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let b = text.as_bytes();
    if !b.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(b.len() / 4 * 3);
    for (k, chunk) in b.chunks(4).enumerate() {
        let last = k + 1 == b.len() / 4;
        let pads = chunk.iter().rev().take_while(|c| **c == b'=').count();
        if pads > 2 || (pads > 0 && !last) {
            return None;
        }
        let mut n = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            let v = if i >= 4 - pads {
                0
            } else {
                B64.iter().position(|x| x == c)? as u32
            };
            n |= v << (18 - 6 * i);
        }
        let bytes = n.to_be_bytes();
        out.extend_from_slice(&bytes[1..4 - pads]);
    }
    Some(out)
}

/// One SCRAM-SHA-256 exchange of a client. The password is zeroed on drop
/// and appears in no message, `Debug` or error.
pub struct ScramClient {
    password: Vec<u8>,
    first_bare: String,
    nonce: String,
    server_signature: Option<[u8; 32]>,
}

impl Drop for ScramClient {
    fn drop(&mut self) {
        self.password.iter_mut().for_each(|b| *b = 0);
        std::hint::black_box(&self.password);
    }
}

impl ScramClient {
    /// `user` is the SCRAM name (PostgreSQL sends an empty one and takes the
    /// startup user); `nonce` is printable ASCII without a comma.
    pub fn new(user: &str, password: &[u8], nonce: &str) -> Self {
        let user = user.replace('=', "=3D").replace(',', "=2C");
        Self {
            password: password.to_vec(),
            first_bare: format!("n={user},r={nonce}"),
            nonce: nonce.to_string(),
            server_signature: None,
        }
    }

    /// The client-first-message: no channel binding, no authzid.
    pub fn client_first(&self) -> String {
        format!("n,,{}", self.first_bare)
    }

    /// The client-final-message for the server-first-message.
    pub fn client_final(&mut self, server_first: &str) -> Result<String, &'static str> {
        let (mut r, mut s, mut i) = (None, None, None);
        for part in server_first.split(',') {
            match part.split_at_checked(2) {
                Some(("r=", v)) => r = Some(v),
                Some(("s=", v)) => s = Some(v),
                Some(("i=", v)) => i = Some(v),
                Some(("m=", _)) => return Err("scram mandatory extension is not supported"),
                _ => {}
            }
        }
        let r = r.ok_or("scram server-first lacks its nonce")?;
        if !r.starts_with(&self.nonce) || r.len() == self.nonce.len() {
            return Err("scram server nonce does not extend the client nonce");
        }
        let salt = s
            .and_then(base64_decode)
            .ok_or("scram server-first lacks a valid salt")?;
        let iterations = i
            .and_then(|i| i.parse::<u32>().ok())
            .filter(|i| (1..=MAX_ITERATIONS).contains(i))
            .ok_or("scram iteration count is invalid")?;
        let salted = hi(&self.password, &salt, iterations);
        let client_key = hmac_sha256(&salted, b"Client Key");
        let stored_key: [u8; 32] = Sha256::digest(client_key).into();
        let without_proof = format!("c=biws,r={r}");
        let auth = format!("{},{server_first},{without_proof}", self.first_bare);
        let signature = hmac_sha256(&stored_key, auth.as_bytes());
        let proof: Vec<u8> = client_key
            .iter()
            .zip(signature)
            .map(|(a, b)| a ^ b)
            .collect();
        let server_key = hmac_sha256(&salted, b"Server Key");
        self.server_signature = Some(hmac_sha256(&server_key, auth.as_bytes()));
        Ok(format!("{without_proof},p={}", base64_encode(&proof)))
    }

    /// Checks the server-final-message's signature in constant time.
    pub fn verify_server_final(&self, server_final: &str) -> Result<(), &'static str> {
        if server_final.split(',').any(|p| p.starts_with("e=")) {
            return Err("scram server refused the client proof");
        }
        let want = self
            .server_signature
            .ok_or("scram server-final came before server-first")?;
        let got = server_final
            .split(',')
            .find_map(|p| p.strip_prefix("v="))
            .and_then(base64_decode)
            .ok_or("scram server-final lacks its signature")?;
        let diff = got.iter().zip(want).fold(0u8, |d, (a, b)| d | (a ^ b));
        if got.len() == 32 && diff == 0 {
            Ok(())
        } else {
            Err("scram server signature does not match")
        }
    }
}
