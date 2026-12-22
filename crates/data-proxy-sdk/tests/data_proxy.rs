//! Port of `workspace/data-proxy-sdk/src/data-proxy.test.ts`, plus extra vectors generated with bun from
//! the TS implementation.

use data_proxy_sdk::{DataProxy, DataProxyOptionsOverride, Environment};

fn private_key() -> Vec<u8> {
    vec![1u8; 32]
}

fn data_proxy() -> DataProxy {
    DataProxy::new(
        Some(Environment::Devnet),
        DataProxyOptionsOverride { private_key: Some(private_key()), ..Default::default() },
    )
    .unwrap()
}

// Data proxy without chain ID configured
fn data_proxy_without_chain_id() -> DataProxy {
    DataProxy::new(None, DataProxyOptionsOverride { private_key: Some(private_key()), ..Default::default() }).unwrap()
}

struct SedaFastProofTestVector<'a> {
    unix_timestamp_ms: u64,
    signature: &'a str,
    public_key: &'a str,
    chain_id: Option<&'a str>,
}

fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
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

fn create_seda_fast_proof(test_vector: &SedaFastProofTestVector) -> String {
    let payload = match test_vector.chain_id {
        Some(chain_id) => format!("{}:{}:{}", test_vector.unix_timestamp_ms, test_vector.signature, chain_id),
        None => format!("{}:{}", test_vector.unix_timestamp_ms, test_vector.signature),
    };
    base64(payload.as_bytes())
}

const PUBLIC_KEY: &str = "031b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f";
const SIG_TS_0_DEVNET: &str = "3078599bcc106c0671fd5dbe1c6d1974c66e3efb83cd39e0dd3ab7ffe578777e3a865ef42bd9e9ac3659624ea47def412f2727a45857cca6902190b5afe2c73100";
const SIG_TS_1782929240000: &str = "dee3c4fa3bd7a3f88d32f5671cbeb8b7af3ddad6ed102f223859633fb1cf437201fbfbf4f47df7d53d842f9457299e4fbe595dc3791fb43a8331d2ca2c7e9de000";

mod sign_data {
    use super::*;

    #[test]
    fn should_sign_valid_data() {
        let signature = data_proxy().sign_data("https://example.com", "get", &[], br#"{"name":"data-proxy"}"#);

        assert_eq!(signature.public_key, PUBLIC_KEY);
        assert_eq!(
            signature.signature,
            "c3e4f2b4c73612ae2da70fa0377b02b107a54d3f7ab9dd74e83f7563eeaf2a5d31ee5a8fe3be64f3fc60ad22c237677091fce1d61a3ba434215e0aac13426d40"
        );
        assert_eq!(signature.version, "0.1.0");
    }

    // Generated with bun from the TS `DataProxy.signData`.
    #[test]
    fn matches_node_secp256k1_vectors() {
        let dp = DataProxy::new(
            None,
            DataProxyOptionsOverride {
                private_key: Some(hex::decode("4c0883a69102937d6231471b5dbb6204fe5129617082792ae468d01a3f362318").unwrap()),
                ..Default::default()
            },
        )
        .unwrap();
        let signed = dp.sign_data("https://example.com/proxy/ü?x=1", "post", br#"{"a":1}"#, "héllo wörld".as_bytes());
        assert_eq!(
            serde_json::to_string(&signed).unwrap(),
            r#"{"signature":"13f79a5df5658bd84bb1e7695afb1255102b67780e6f31ce8ec472eabf38cf7012d001468efcaa29d64ac94aa9d1f7f621d21c6a10a79afb4d20887af9321e5e","publicKey":"024e3b81af9c2234cad09d679ce6035ed1392347ce64ce405f5dcd36228a25de6e","recId":0,"version":"0.1.0"}"#
        );

        let vectors = [
            ("572e90fbf0204ea21f56594c91f77a9446871b4a6f8cd1ff128121503feb29935692a1ed023569cab707c02bd45e7fa7965be7a404ccdb3f0086ec2aad8eac79", 0),
            ("6ababd41c494fb1a08e48c5d42583b971f7a427e883f0513af4724e67f295d1b451cef4189c8765b2e6336c9d10b92229a821a2ef007fb9164243de70d754609", 0),
            ("62f67c00e74d3dfa14c38030518e1b45d04433981c52b1da50d13c8c5e1d1f312e6b948ff24b46c5f40d911e8ae330f52fc30b7e213c8f1357ad3eb23469a105", 0),
            ("98c0a2b36b624e3d8c2aad44c258d67a33ebd8e45a6a549d31cebb7a8ccbb432737692aca8bfc2c9dd0afa9423e282c5d46c6101b607f4e11451048b36609e97", 1),
            ("ebb80099deea807dfed24854d7bc2cb4e762e1ffb25df053d57573cc9883220174254fae60de8e3fd3bfb246d364c4026f85050a9054da15e44522f1f14ed454", 1),
            ("1da82084b1a0821f14dbcc3594c2f9f142efd9d4a36bc11dbd441d20739cdc394b6c3c88b6fb48c33f26526cb5ddef196272c5405c482aa26233b9c955d7be49", 0),
        ];
        for (i, (signature, rec_id)) in vectors.iter().enumerate() {
            let signed = dp.sign_data(&format!("u{i}"), "get", &[], &[i as u8]);
            assert_eq!(signed.signature, *signature, "vector {i}");
            assert_eq!(signed.rec_id, *rec_id, "vector {i}");
        }

        let signed = data_proxy().sign_data("", "Delete", &[], &[]);
        assert_eq!(
            signed.signature,
            "0ac51e808e2a47c13ac3a58ebb45698e9c0b2e8af6bd85cbe1dbc4ea67aa6d02285f0837b755dc5294b632b69623fc836fd2a3ebe170c76e374afb27ef4b7672"
        );
    }
}

mod hash_inputs {
    use super::*;

    #[test]
    fn should_hash_and_concatenate_the_inputs() {
        let message = data_proxy().generate_message("https://example.com", "get", &[], br#"{"name":"data-proxy"}"#);
        assert_eq!(
            hex::encode(message),
            "edba3f8cfcd4165f73cd4641ced2b2ec0d3ba4338e3eec30edd58777d86b53b25a61babeb76c554783ca90a1a250e84f1b703409fdff33c217ab64dd51f05199c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a4706db57ed7cc68d9897b06df02ed002ce206633eec05690d504d61789ae87db019"
        );
    }
}

mod decode_proof {
    use super::*;

    #[test]
    fn should_decode_a_proof() {
        let proof = format!(
            "{PUBLIC_KEY}:1:c3e4f2b4c73612ae2da70fa0377b02b107a54d3f7ab9dd74e83f7563eeaf2a5d31ee5a8fe3be64f3fc60ad22c237677091fce1d61a3ba434215e0aac13426d40"
        );
        let decoded = data_proxy().decode_proof(&base64(proof.as_bytes())).unwrap();

        assert_eq!(hex::encode(&decoded.public_key), PUBLIC_KEY);
        assert_eq!(decoded.dr_id, "1");
        assert_eq!(
            hex::encode(&decoded.signature),
            "c3e4f2b4c73612ae2da70fa0377b02b107a54d3f7ab9dd74e83f7563eeaf2a5d31ee5a8fe3be64f3fc60ad22c237677091fce1d61a3ba434215e0aac13426d40"
        );
    }

    // Generated with bun from the TS `DataProxy.decodeProof`.
    #[test]
    fn matches_buffer_semantics() {
        let dp = data_proxy();
        let ok = [
            ("aa:1:bb", ("aa", "1", "bb")),
            ("0g:x:zz", ("", "x", "")),
            ("aa:1:bb:cc", ("aa", "1", "bb")),
            ("abc::", ("ab", "", "")),
        ];
        for (input, (public_key, dr_id, signature)) in ok {
            let decoded = dp.decode_proof(&base64(input.as_bytes())).unwrap();
            assert_eq!(hex::encode(&decoded.public_key), public_key, "{input:?}");
            assert_eq!(decoded.dr_id, dr_id, "{input:?}");
            assert_eq!(hex::encode(&decoded.signature), signature, "{input:?}");
        }

        let decoded = dp.decode_proof("YWE6MTpiYg").unwrap();
        assert_eq!((hex::encode(decoded.public_key), decoded.dr_id), ("aa".to_string(), "1".to_string()));

        for input in ["aa:1", "aa", ""] {
            let err = dp.decode_proof(&base64(input.as_bytes())).unwrap_err();
            assert_eq!(err.tag(), "FailedToDecodeProofError");
            assert_eq!(
                err.to_string(),
                "Failed to decode proof: TypeError [ERR_INVALID_ARG_TYPE]: The first argument must be of type string or an instance of Buffer, ArrayBuffer, or Array or an Array-like Object. Received undefined"
            );
        }
    }
}

mod decode_fast_proof {
    use super::*;

    fn assert_decodes(dp: &DataProxy, test_vector: &SedaFastProofTestVector) {
        let decoded = dp.decode_seda_fast_proof(&create_seda_fast_proof(test_vector)).unwrap();
        assert_eq!(decoded.unix_timestamp_ms, test_vector.unix_timestamp_ms);
        assert_eq!(hex::encode(&decoded.public_key), test_vector.public_key);
        assert_eq!(hex::encode(&decoded.signature), test_vector.signature);
    }

    #[test]
    fn should_decode_a_valid_seda_fast_proof_with_chain_id() {
        assert_decodes(
            &data_proxy(),
            &SedaFastProofTestVector {
                unix_timestamp_ms: 0,
                public_key: PUBLIC_KEY,
                signature: SIG_TS_0_DEVNET,
                chain_id: Some("seda-1-devnet"),
            },
        );
    }

    #[test]
    fn should_accept_a_seda_fast_proof_without_chain_id_even_when_chain_id_is_configured() {
        assert_decodes(
            &data_proxy(),
            &SedaFastProofTestVector {
                unix_timestamp_ms: 1782929240000,
                public_key: PUBLIC_KEY,
                signature: SIG_TS_1782929240000,
                chain_id: None,
            },
        );
    }

    #[test]
    fn should_decode_a_valid_seda_fast_proof_without_chain_id_when_chain_id_is_not_configured() {
        assert_decodes(
            &data_proxy_without_chain_id(),
            &SedaFastProofTestVector {
                unix_timestamp_ms: 1782929240000,
                public_key: PUBLIC_KEY,
                signature: SIG_TS_1782929240000,
                chain_id: None,
            },
        );
    }

    #[test]
    fn should_decode_a_valid_seda_fast_proof_with_chain_id_when_chain_id_is_not_configured() {
        assert_decodes(
            &data_proxy_without_chain_id(),
            &SedaFastProofTestVector {
                unix_timestamp_ms: 0,
                public_key: PUBLIC_KEY,
                signature: SIG_TS_0_DEVNET,
                chain_id: Some("seda-1-devnet"),
            },
        );
    }

    #[test]
    fn should_not_recover_the_expected_public_key_from_the_proof_if_it_was_tampered_with() {
        let decoded = data_proxy()
            .decode_seda_fast_proof(&create_seda_fast_proof(&SedaFastProofTestVector {
                unix_timestamp_ms: 1000,
                public_key: "",
                signature: SIG_TS_0_DEVNET,
                chain_id: Some("seda-1-devnet"),
            }))
            .unwrap();

        assert_ne!(hex::encode(&decoded.public_key), PUBLIC_KEY);
    }

    #[test]
    fn should_return_an_error_if_the_chain_id_is_invalid() {
        let error = data_proxy()
            .decode_seda_fast_proof(&create_seda_fast_proof(&SedaFastProofTestVector {
                unix_timestamp_ms: 0,
                public_key: "",
                signature: SIG_TS_0_DEVNET,
                chain_id: Some("seda-1-testnet"),
            }))
            .unwrap_err();

        assert!(error.error.contains("Invalid client chain id"));
        assert_eq!(error.tag(), "FailedToDecodeSedaFastProofError");
        assert_eq!(
            error.to_string(),
            "Failed to decode SEDA Fast proof: Invalid client chain id: seda-1-testnet, wanted: seda-1-devnet"
        );
    }
}

mod constructor {
    use super::*;

    #[test]
    fn options_merge_like_object_spread() {
        let dp = data_proxy();
        assert_eq!(dp.options.chain_id.as_deref(), Some("seda-1-devnet"));
        assert_eq!(dp.options.rpc_url, "https://rpc.devnet.seda.xyz");
        assert_eq!(dp.options.explorer_url, "https://devnet.test.explorer.seda.xyz");
        assert_eq!(dp.options.fast_max_proof_age_ms, 300000.0);
        assert!(dp.options.fast_allowed_clients.is_empty());
        assert_eq!(dp.options.core_contract, None);
        assert_eq!(dp.version, "0.1.0");
        assert_eq!(dp.public_key_hex(), PUBLIC_KEY);

        let dp = data_proxy_without_chain_id();
        assert_eq!(dp.options.chain_id, None);
        assert_eq!(dp.options.rpc_url, "");
        assert_eq!(dp.options.explorer_url, "");
        assert_eq!(dp.options.fast_max_proof_age_ms, 300000.0);
        assert_eq!(dp.environment, None);

        let dp = DataProxy::new(
            Some(Environment::Mainnet),
            DataProxyOptionsOverride {
                private_key: Some(private_key()),
                rpc_url: Some("http://localhost:26657".into()),
                fast_allowed_clients: Some(vec!["abc".into()]),
                fast_max_proof_age_ms: Some(1000.0),
                core_contract: Some("seda1core".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(dp.options.chain_id.as_deref(), Some("seda-1"));
        assert_eq!(dp.options.rpc_url, "http://localhost:26657");
        assert_eq!(dp.options.explorer_url, "https://explorer.seda.xyz");
        assert_eq!(dp.options.fast_allowed_clients, vec!["abc".to_string()]);
        assert_eq!(dp.options.fast_max_proof_age_ms, 1000.0);
        assert_eq!(dp.options.core_contract.as_deref(), Some("seda1core"));
    }

    #[test]
    fn invalid_private_keys_are_rejected_like_node_secp256k1() {
        let err = DataProxy::new(None, DataProxyOptionsOverride::default()).unwrap_err();
        assert_eq!(err.to_string(), "Expected private key to be an Uint8Array with length 32");
        let err =
            DataProxy::new(None, DataProxyOptionsOverride { private_key: Some(vec![0; 32]), ..Default::default() })
                .unwrap_err();
        assert_eq!(err.to_string(), "Private Key is invalid");
    }

    #[test]
    fn environment_parse() {
        for env in Environment::ALL {
            assert_eq!(Environment::parse(env.as_str()), Some(env));
        }
        assert_eq!(Environment::parse("Mainnet"), None);
        assert_eq!(Environment::parse("local"), None);
    }

    #[test]
    fn fast_proof_verification_uses_options() {
        let dp = DataProxy::new(
            Some(Environment::Devnet),
            DataProxyOptionsOverride {
                private_key: Some(private_key()),
                fast_allowed_clients: Some(vec![PUBLIC_KEY.into()]),
                fast_max_proof_age_ms: Some(f64::MAX),
                ..Default::default()
            },
        )
        .unwrap();
        let decoded = dp
            .decode_seda_fast_proof(&create_seda_fast_proof(&SedaFastProofTestVector {
                unix_timestamp_ms: 0,
                public_key: PUBLIC_KEY,
                signature: SIG_TS_0_DEVNET,
                chain_id: Some("seda-1-devnet"),
            }))
            .unwrap();
        let result = dp.verify_fast_proof(&decoded);
        assert!(result.is_valid);
        assert_eq!(result.status.as_str(), "eligible");

        let result = data_proxy().verify_fast_proof(&decoded);
        assert_eq!(result.status.as_str(), "fast_unix_timestamp_too_old");
    }
}
