use super::*;

const PASSPHRASE: &[u8] = b"correct horse battery staple";

#[test]
fn km_roundtrip_and_decrypt() {
    let salt = [7u8; 16];
    let sek = [9u8; 16];
    let mut crypto = SessionCrypto::new(PASSPHRASE).unwrap();
    let kek = derive_kek(PASSPHRASE, &salt, KeyLength::Aes128).unwrap();
    let km = KmMessage::build(KmKeys::Even, KeyLength::Aes128, salt, &sek, &[], &kek).unwrap();
    let (state, response) = crypto.process_km(&km);
    assert_eq!(state, KmState::Secured);
    assert_eq!(response, km);

    // The sender encrypts with the same SEK/salt; the receiver decrypts.
    let sender = AesCtr::new(&sek).unwrap();
    let mut plaintext = b"hello srt encryption".to_vec();
    let mut ciphertext = plaintext.clone();
    sender.apply(&salt, 42, &mut ciphertext);
    assert_ne!(ciphertext, plaintext);
    assert!(crypto.decrypt(42, 1, &mut ciphertext));
    assert_eq!(ciphertext, plaintext);
    let _ = &mut plaintext;
}

#[test]
fn wrong_passphrase_is_rejected() {
    let salt = [1u8; 16];
    let sek = [2u8; 16];
    let kek = derive_kek(PASSPHRASE, &salt, KeyLength::Aes128).unwrap();
    let km = KmMessage::build(KmKeys::Even, KeyLength::Aes128, salt, &sek, &[], &kek).unwrap();
    let mut crypto = SessionCrypto::new(b"wrong passphrase!!").unwrap();
    let (state, response) = crypto.process_km(&km);
    assert_eq!(state, KmState::BadSecret);
    assert_eq!(response, vec![4, 0, 0, 0]);
}

#[test]
fn pbkdf2_matches_known_vectors() {
    let mut out = [0u8; 20];
    pbkdf2_hmac_sha1(b"password", b"salt", 1, &mut out);
    assert_eq!(
        out,
        [
            0x0c, 0x60, 0xc8, 0x0f, 0x96, 0x1f, 0x0e, 0x71, 0xf3, 0xa9, 0xb5, 0x24, 0xaf, 0x60,
            0x12, 0x06, 0x2f, 0xe0, 0x37, 0xa6
        ]
    );
    let mut out = [0u8; 20];
    pbkdf2_hmac_sha1(b"password", b"salt", 4096, &mut out);
    assert_eq!(
        out,
        [
            0x4b, 0x00, 0x79, 0x01, 0xb7, 0x65, 0x48, 0x9a, 0xbe, 0xad, 0x49, 0xd9, 0x26, 0xf7,
            0x21, 0xd0, 0x65, 0xa4, 0x29, 0xc1
        ]
    );
}

#[test]
fn wrap_roundtrip_for_all_key_lengths() {
    for key_len in [KeyLength::Aes128, KeyLength::Aes192, KeyLength::Aes256] {
        let kek = vec![0x33u8; key_len.bytes()];
        let key = vec![0x44u8; key_len.bytes()];
        let wrapped = wrap_key(&kek, &key).unwrap();
        assert_eq!(wrapped.len(), 8 + key_len.bytes());
        assert_eq!(unwrap_key(&kek, &wrapped).unwrap(), key);
    }
}

#[test]
fn wrap_matches_rfc3394_vector() {
    // RFC 3394 §4.1 test vector (128-bit KEK, 128-bit key).
    let kek = [
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E,
        0x0F,
    ];
    let key = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE,
        0xFF,
    ];
    let wrapped = wrap_key(&kek, &key).unwrap();
    assert_eq!(
        wrapped,
        vec![
            0x1F, 0xA6, 0x8B, 0x0A, 0x81, 0x12, 0xB4, 0x47, 0xAE, 0xF3, 0x4B, 0xD8, 0xFB, 0x5A,
            0x7B, 0x82, 0x9D, 0x3E, 0x86, 0x23, 0x71, 0xD2, 0xCF, 0xE5
        ]
    );
    assert_eq!(unwrap_key(&kek, &wrapped).unwrap(), key);
}
