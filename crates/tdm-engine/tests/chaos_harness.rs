mod common;

use aes::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
use sha2::{Digest, Sha256};

use common::{ChaosConfig, ChaosServer, expected_hls_sha256, expected_sha256};

type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;

#[tokio::test]
async fn chaos_server_serves_206_slices_and_matches_deterministic_sha256() {
    let cfg = ChaosConfig {
        total_size: 256 * 1024,
        ..Default::default()
    };
    let server = ChaosServer::start(cfg.clone()).await;
    let client = reqwest::Client::new();

    let head = client.head(server.range_url()).send().await.unwrap();
    assert_eq!(head.status(), reqwest::StatusCode::OK);
    assert_eq!(head.headers().get("accept-ranges").unwrap(), "bytes");
    assert_eq!(
        head.headers().get("content-length").unwrap(),
        &cfg.total_size.to_string()
    );

    let p1 = client
        .get(server.range_url())
        .header("range", "bytes=0-131071")
        .send()
        .await
        .unwrap();
    assert_eq!(p1.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    let b1 = p1.bytes().await.unwrap();

    let p2 = client
        .get(server.range_url())
        .header("range", "bytes=131072-262143")
        .send()
        .await
        .unwrap();
    assert_eq!(p2.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    let b2 = p2.bytes().await.unwrap();

    let mut hasher = Sha256::new();
    hasher.update(&b1);
    hasher.update(&b2);
    assert_eq!(hex::encode(hasher.finalize()), expected_sha256(cfg.seed, cfg.total_size));
}

#[tokio::test]
async fn chaos_server_injects_rst_429_and_aes128_hls() {
    let cfg = ChaosConfig {
        total_size: 128 * 1024,
        rst_probability: 1.0,
        rst_after_bytes: 16 * 1024,
        rate_limit_429_every_n: Some(1),
        ..Default::default()
    };
    let server = ChaosServer::start(cfg.clone()).await;
    let client = reqwest::Client::new();

    // First request hits 429
    let r429 = client.get(server.range_url()).send().await.unwrap();
    assert_eq!(r429.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
    assert!(server.metrics().status_429_injected.load(std::sync::atomic::Ordering::Relaxed) >= 1);

    // AES-128 HLS decryption verification
    let key: [u8; 16] = client
        .get(format!("{}/hls/key.bin", server.base_url))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap()
        .to_vec()
        .try_into()
        .unwrap();
    let init = client
        .get(format!("{}/hls/init.mp4", server.base_url))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();

    let mut hasher = Sha256::new();
    hasher.update(&init);
    for idx in 0..cfg.hls_segment_count {
        let ct = client
            .get(format!("{}/hls/seg/{idx}", server.base_url))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let pt = Aes128CbcDec::new(&key.into(), &cfg.hls_aes_iv.into())
            .decrypt_padded_vec::<Pkcs7>(&ct)
            .unwrap();
        hasher.update(&pt);
    }
    assert_eq!(hex::encode(hasher.finalize()), expected_hls_sha256(&cfg));
}
