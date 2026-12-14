use k256::elliptic_curve::group::{Group, GroupEncoding};
use k256::elliptic_curve::ops::Reduce;
use k256::elliptic_curve::point::DecompressPoint;
use k256::elliptic_curve::subtle::Choice;
use k256::{AffinePoint, FieldBytes, ProjectivePoint, Scalar};
use sha3::{Digest, Keccak256};

use crate::errors::FailedToDecodeSedaFastProofError;
use crate::js;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedSedaFastProof {
    /// Compressed secp256k1 public key recovered from the signature.
    pub public_key: Vec<u8>,
    pub unix_timestamp_ms: u64,
    pub signature: Vec<u8>,
}

/// "{unixTimestampMs}:{signatureAsHexString}" — signed over keccak256(timestamp)
/// or:
/// "{unixTimestampMs}:{signatureAsHexString}:{clientChainId}" — signed over keccak256(timestamp || chainId)
pub fn decode_seda_fast_proof(
    proof: &str,
    chain_id: Option<&str>,
) -> Result<DecodedSedaFastProof, FailedToDecodeSedaFastProofError> {
    let decoded = js::base64_decode_lenient(proof);
    let text = String::from_utf8_lossy(&decoded);
    let parts: Vec<&str> = text.split(':').collect();

    if parts.len() != 2 && parts.len() != 3 {
        return Err(FailedToDecodeSedaFastProofError::new(format!(
            "Invalid proof format: expected 2 or 3 colon-separated fields, got {}",
            parts.len()
        )));
    }

    let unix_timestamp_ms = parts[0];
    let signature = parts[1];
    let client_chain_id = parts.get(2).copied();

    // Check proof's chain ID only if it is present and a chain ID is configured.
    if let (Some(client_chain_id), Some(chain_id)) = (client_chain_id, chain_id) {
        if client_chain_id != chain_id {
            return Err(FailedToDecodeSedaFastProofError::new(format!(
                "Invalid client chain id: {client_chain_id}, wanted: {chain_id}"
            )));
        }
    }

    let timestamp = js::parse_bigint(unix_timestamp_ms).map_err(FailedToDecodeSedaFastProofError::new)?;
    let timestamp_buffer = js::bigint_to_u64_be(&timestamp).map_err(FailedToDecodeSedaFastProofError::new)?;

    let mut hasher = Keccak256::new();
    hasher.update(timestamp_buffer);
    if let Some(client_chain_id) = client_chain_id {
        hasher.update(client_chain_id.as_bytes());
    }
    let message_hash: [u8; 32] = hasher.finalize().into();

    let signature = js::hex_decode_lenient(signature);
    let public_key = recover_compressed_pubkey(&signature, &message_hash).map_err(FailedToDecodeSedaFastProofError::new)?;

    Ok(DecodedSedaFastProof {
        public_key: public_key.to_vec(),
        unix_timestamp_ms: u64::from_be_bytes(timestamp_buffer),
        signature,
    })
}

const N: [u8; 32] = hex_32("fffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141");
const P: [u8; 32] = hex_32("fffffffffffffffffffffffffffffffffffffffffffffffffffffffefffffc2f");
/// `p mod n` (= p - n since n < p < 2n).
const P_MOD_N: [u8; 32] = hex_32("000000000000000000000000000000014551231950b75fc4402da1722fc9baee");

const fn hex_32(s: &str) -> [u8; 32] {
    const fn nibble(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            _ => panic!("invalid hex"),
        }
    }
    let bytes = s.as_bytes();
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = (nibble(bytes[2 * i]) << 4) | nibble(bytes[2 * i + 1]);
        i += 1;
    }
    out
}

fn add_256(a: &[u8; 32], b: &[u8; 32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let mut carry = 0u16;
    for i in (0..32).rev() {
        let v = a[i] as u16 + b[i] as u16 + carry;
        out[i] = v as u8;
        carry = v >> 8;
    }
    out
}

fn sub_256(a: &[u8; 32], b: &[u8; 32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let mut borrow = 0i16;
    for i in (0..32).rev() {
        let mut v = a[i] as i16 - b[i] as i16 - borrow;
        borrow = 0;
        if v < 0 {
            v += 256;
            borrow = 1;
        }
        out[i] = v as u8;
    }
    out
}

/// cosmjs `ExtendedSecp256k1Signature.fromFixedLength` + `Secp256k1.recoverPubkey` (elliptic) +
/// `Secp256k1.compressPubkey`. Unlike libsecp256k1, elliptic accepts non-canonical `r`/`s` (>= n).
fn recover_compressed_pubkey(signature: &[u8], message_hash: &[u8; 32]) -> Result<[u8; 33], String> {
    if signature.len() != 65 {
        return Err(format!("Error: Got invalid data length {}. Expected 32 + 32 + 1", signature.len()));
    }
    if signature[..32].iter().all(|b| *b == 0) {
        return Err("Error: Unsigned integer r must be encoded as unpadded big endian.".into());
    }
    if signature[32..64].iter().all(|b| *b == 0) {
        return Err("Error: Unsigned integer s must be encoded as unpadded big endian.".into());
    }
    let recovery = signature[64];
    if recovery > 4 {
        return Err("Error: The recovery parameter must be one of 0, 1, 2, 3.".into());
    }
    if recovery & 3 != recovery {
        return Err("Error: The recovery param is more than two bits".into());
    }

    let r: [u8; 32] = signature[..32].try_into().expect("length checked");
    let s: [u8; 32] = signature[32..64].try_into().expect("length checked");
    let is_y_odd = recovery & 1;
    let is_second_key = recovery >> 1 == 1;

    if is_second_key && r >= P_MOD_N {
        return Err("Error: Unable to find sencond key candinate".into());
    }

    let mut x = if is_second_key { add_256(&r, &N) } else { r };
    if x >= P {
        x = sub_256(&x, &P);
    }
    let big_r = Option::<AffinePoint>::from(AffinePoint::decompress(&FieldBytes::from(x), Choice::from(is_y_odd)))
        .ok_or_else(|| "Error: invalid point".to_string())?;

    let r_scalar = <Scalar as Reduce<FieldBytes>>::reduce(&FieldBytes::from(r));
    let r_inv = Option::<Scalar>::from(r_scalar.invert()).unwrap_or(Scalar::ZERO);
    let e = <Scalar as Reduce<FieldBytes>>::reduce(&FieldBytes::from(*message_hash));
    let s_scalar = <Scalar as Reduce<FieldBytes>>::reduce(&FieldBytes::from(s));

    let s1 = -(e * r_inv);
    let s2 = s_scalar * r_inv;
    let q = ProjectivePoint::GENERATOR * s1 + ProjectivePoint::from(big_r) * s2;

    if bool::from(q.is_identity()) {
        return Err("Error: Unknown point format".into());
    }

    let compressed = q.to_affine().to_bytes();
    let mut out = [0u8; 33];
    out.copy_from_slice(compressed.as_slice());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PUBKEY: &str = "031b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f";
    const SIG_TS_16: &str = "fba56b65dad0e51acf5632914c0b7442a8a485f484dfb553089b28defc1bc27a6a290d6cc45f62882f9c9343325d11bb9fbf94fcb58da13e32260976e3123d7201";

    fn ok(proof_b64: &str, chain_id: Option<&str>) -> DecodedSedaFastProof {
        decode_seda_fast_proof(proof_b64, chain_id).unwrap()
    }

    fn err(proof_b64: &str, chain_id: Option<&str>) -> String {
        decode_seda_fast_proof(proof_b64, chain_id).unwrap_err().to_string()
    }

    fn b64(s: &str) -> String {
        const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in s.as_bytes().chunks(3) {
            let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
            let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    // Vectors generated with bun against the TS `decodeSedaFastProof` (cosmjs/elliptic).
    #[test]
    fn timestamp_parsing_like_js_bigint() {
        for ts in ["0x10", " 16 ", "+16", "0b10000", "16"] {
            let decoded = ok(&b64(&format!("{ts}:{SIG_TS_16}")), None);
            assert_eq!(decoded.unix_timestamp_ms, 16, "{ts:?}");
            assert_eq!(hex::encode(&decoded.public_key), PUBKEY, "{ts:?}");
            assert_eq!(hex::encode(&decoded.signature), SIG_TS_16);
        }
        // Empty timestamp is BigInt("") = 0n, so a different key is recovered.
        let decoded = ok(&b64(&format!(":{SIG_TS_16}")), None);
        assert_eq!(decoded.unix_timestamp_ms, 0);
        assert_eq!(hex::encode(&decoded.public_key), "02d8bd9ccd5c034b7497b17362a9051cf71ca4d983e17d8214c3f831caede64bc3");
    }

    #[test]
    fn timestamp_errors() {
        let range = "Failed to decode SEDA Fast proof: RangeError [ERR_OUT_OF_RANGE]: The value of \"value\" is out of range. It must be >= 0n and < 2n ** 64n. Received ";
        assert_eq!(err(&b64(&format!("-1:{SIG_TS_16}")), None), format!("{range}-1n"));
        assert_eq!(
            err(&b64(&format!("18446744073709551616:{SIG_TS_16}")), None),
            format!("{range}18_446_744_073_709_551_616n")
        );
        assert_eq!(
            err(&b64(&format!("0x1ffffffffffffffff:{SIG_TS_16}")), None),
            format!("{range}36_893_488_147_419_103_231n")
        );
        assert_eq!(
            err(&b64(&format!("1.5:{SIG_TS_16}")), None),
            "Failed to decode SEDA Fast proof: SyntaxError: Cannot convert 1.5 to a BigInt"
        );
        assert_eq!(
            err(&b64(&format!("-0x1:{SIG_TS_16}")), None),
            "Failed to decode SEDA Fast proof: SyntaxError: Cannot convert -0x1 to a BigInt"
        );
    }

    #[test]
    fn signature_errors_match_cosmjs_and_elliptic() {
        let sig_body = &SIG_TS_16[..128];
        let cases = [
            (format!("16:{sig_body}"), "Error: Got invalid data length 64. Expected 32 + 32 + 1"),
            (format!("16:{sig_body}05"), "Error: The recovery parameter must be one of 0, 1, 2, 3."),
            (format!("16:{sig_body}04"), "Error: The recovery param is more than two bits"),
            (format!("16:{sig_body}02"), "Error: Unable to find sencond key candinate"),
            (format!("16:{sig_body}03"), "Error: Unable to find sencond key candinate"),
            (
                format!("16:{}{}", "00".repeat(32), &SIG_TS_16[64..]),
                "Error: Unsigned integer r must be encoded as unpadded big endian.",
            ),
            (
                format!("16:{}{}{}", &SIG_TS_16[..64], "00".repeat(32), &SIG_TS_16[128..]),
                "Error: Unsigned integer s must be encoded as unpadded big endian.",
            ),
            (
                format!("16:{}{}00", "fffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141", &SIG_TS_16[64..128]),
                "Error: Unknown point format",
            ),
            (
                format!("16:{}{}00", "fffffffffffffffffffffffffffffffffffffffffffffffffffffffefffffc2e", &SIG_TS_16[64..128]),
                "Error: invalid point",
            ),
            (format!("16:{}{}00", "0".repeat(63) + "5", &SIG_TS_16[64..128]), "Error: invalid point"),
            (format!("16:{}{}02", "0".repeat(63) + "5", &SIG_TS_16[64..128]), "Error: invalid point"),
        ];
        for (proof, expected) in cases {
            assert_eq!(err(&b64(&proof), None), format!("Failed to decode SEDA Fast proof: {expected}"), "{proof}");
        }
    }

    /// Non-canonical signatures (r >= n, r >= p, s >= n, r = n, s = n) that elliptic accepts.
    #[test]
    fn non_canonical_signatures_match_elliptic() {
        let vectors = [
            ("MTMwNDcxODA2MzA3ODIzMjM1MTE6ZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmY0NzM2NWQ0ZTNjNDg2NjI5ZmVmM2U0YzQ0NDMxZWI1NWIyOTUwNjMzZDIwZDZlNWQxY2Q5MGM4YmI3NjE1MDZmNTMzMjczZDM1NzJlOGU1NjkyZmU4MDA3NDM5NWYxYmUwMA==", "0399f9545951c5d0123a6f8f98a364388c6c88f174a9aa31a720cfd4935ae20f7a"),
            ("ODM1OTUxMjExNzg4Mzg1MjY4NzpiNGIzM2JlYzQ0ZDA2M2FkMDY1YmU2OTZhMTM1N2QwZWM5ZDI2YTQzMDhjNmJjZDJkYWIzMzAyMmE0YjljYWRmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZlNzIxOGQwZmU3MTM4ZDk5MGZkMDQzMDIzOTE3MjgyMTAwOmNoYWlu", "02157fa8c364c4313938f127f0a9a6becaec060d3567128eb5ad27cb4e48b6fe7f"),
            ("MTY2ODMwMzEwNzk3MDI2NjIxOTU6ZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmY1ZDM5YzQwNTIyYWQ1NmRlMmU0YTQwZmVjY2VlMmEzNjU3ZjZjY2U2YjIyNjAzZTEzZTYzNTZjODA4Nzc5OWYzMWQzMGMxNWEwMA==", "025f5293470d04739734ca82bddf2f46951c054ddf94059befb45567f6de7ee2de"),
            ("MTQ4NTcyMzc2Njg4NDY2NDgxODE6MDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDEwYmUwYjM4NTRlYjA2N2FhN2IzYzVhZGQ4MjJhYzc2ZGUyY2QxYjJjOWQxZGI1YzY3YjU4MGQ3OTAzZTFhYjZiZmVhMDRmYWQ2MDRiNmU0YzM1MGFjYzE4MzNiNzIzNGMwMjpjaGFpbg==", "0260690068bc3583f6cf3003a7f031f6342be58114f71472456218ab1edede398b"),
            ("MTY1MDA2NTU4ODg1MzUxNTUyNzo4ZWU0MzM2MzczZjU2M2JiNDI0OWQ0OGY0MzU3ZDViNGEyYzZlYzNhN2I1NmUxOWM1Y2QxNThiYTE2YTc2YjBlZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmViYWFlZGNlNmFmNDhhMDNiYmZkMjVlOGNkMDM2NDE0MTAwOmNoYWlu", "029bbeb7680b0e83c85a106b831d257e0def112b6c5e72f576fed15ece4faef9f8"),
            ("MTU0MTY2MzQxMDkxODc4NTcyNzc6ZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmViYWFlZGNlNmFmNDhiMGRlZGJkZmI2N2RkY2JmODM5NTAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwNWJkNjUxZWRlZDY3OTQ1N2QwMzQzZjA0YTZlY2U1M2Q2MTQwMg==", "ERR Error: Unable to find sencond key candinate"),
            ("OTQ3MzQxNzYyNzg2NDUxNDg1OTpmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZjgxNzY1MTU1ZDQxMDk3OGQ3ZDQyMDFhNDU1ZDdjODdiZGEyN2FjNmNmYmEyNGU3ODc3OWJmOWFiZDE3MjM1NDgzNzkwYWMwNTNhZDA4ZDgwOGFkZThjMzc1NzdjNWI5MjAw", "ERR Error: invalid point"),
            ("MTU1MTkyMTg5NDQxNjg2MTEzNTY6ZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmViYWFlZGNlNmFmNDhhMDNiYmZkMjVlOGNkMDM2NDE0MTRlMjkwNDliYjIwODg4NWRhMDZmNzNjZDA0YTdkNTg2MjEwMWU3ZWEzOWU0N2ExYTJmMzJkZjZkMGNmMDM1NWIwMQ==", "ERR Error: Unknown point format"),
        ];
        for (proof, expected) in vectors {
            let actual = match decode_seda_fast_proof(proof, None) {
                Ok(decoded) => hex::encode(decoded.public_key),
                Err(e) => format!("ERR {}", e.error),
            };
            assert_eq!(actual, expected, "{proof}");
        }
    }

    #[test]
    fn high_s_signature_is_accepted() {
        let decoded = ok(&b64("16:fba56b65dad0e51acf5632914c0b7442a8a485f484dfb553089b28defc1bc27a95d6f2933ba09d77d0636cbccda2ee431aef47e9f9bafefd8dac5515ed2403cf00"), None);
        assert_eq!(hex::encode(&decoded.public_key), PUBKEY);
    }

    #[test]
    fn trailing_garbage_in_hex_signature_is_ignored() {
        let decoded = ok(&b64(&format!("16:{SIG_TS_16}zz")), None);
        assert_eq!(hex::encode(&decoded.public_key), PUBKEY);
        assert_eq!(hex::encode(&decoded.signature), SIG_TS_16);
    }

    #[test]
    fn chain_id_handling() {
        let decoded = ok(&b64(&format!("16:{SIG_TS_16}:seda-1-devnet")), Some("seda-1-devnet"));
        assert_eq!(hex::encode(&decoded.public_key), "02d2b22cd02dd0948e1bc91ee7568fbcb5af5c28295c45a9ec5547775bd7138317");
        assert_eq!(
            err(&b64(&format!("16:{SIG_TS_16}:")), Some("seda-1-devnet")),
            "Failed to decode SEDA Fast proof: Invalid client chain id: , wanted: seda-1-devnet"
        );
        let decoded = ok(&b64(&format!("16:{SIG_TS_16}:x")), None);
        assert_eq!(hex::encode(&decoded.public_key), "03dca9006f23805161ad8d993fc0b58cc847071d3b0261760c6c16e0dd9d0e0d6f");
        let decoded = ok(&b64(&format!("16:{SIG_TS_16}")), Some("anything"));
        assert_eq!(hex::encode(&decoded.public_key), PUBKEY);
    }

    #[test]
    fn field_count_errors() {
        for (proof, n) in [("YTpiOmM6ZA==", 4), ("YWJj", 1), ("", 1)] {
            assert_eq!(
                err(proof, None),
                format!("Failed to decode SEDA Fast proof: Invalid proof format: expected 2 or 3 colon-separated fields, got {n}")
            );
        }
    }

    #[test]
    fn lenient_base64() {
        let raw = b64(SIG_TS_16).replace('=', "");
        let decoded = ok(&format!("MTY6!!{raw}"), None);
        assert_eq!(hex::encode(&decoded.public_key), PUBKEY);
    }
}
