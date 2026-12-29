//! Exercise the actual C packet implementation and its linked EVP provider.

use std::ffi::{c_int, c_void};

// Test-only declarations from moonlight-common-c/src/PlatformCrypto.h.
unsafe extern "C" {
    fn PltCreateCryptoContext(replay_windows: u8) -> *mut c_void;
    fn PltDestroyCryptoContext(ctx: *mut c_void);
    fn PltDecryptMessage(
        ctx: *mut c_void,
        algorithm: c_int,
        flags: c_int,
        window: u8,
        sequence: u32,
        key: *mut u8,
        key_len: c_int,
        iv: *mut u8,
        iv_len: c_int,
        tag: *mut u8,
        tag_len: c_int,
        input: *mut u8,
        input_len: c_int,
        output: *mut u8,
        output_len: *mut c_int,
    ) -> bool;
}

#[test]
fn native_core_authenticates_gcm_packets_and_rejects_replays() {
    const AES_GCM: c_int = 2;
    // AES-128-GCM known-answer vector with an all-zero key, IV and plaintext.
    const TAG: [u8; 16] = 0xab6e47d42cec13bdf53a67b21257bddfu128.to_be_bytes();
    const CIPHERTEXT: [u8; 16] = 0x0388dace60b6a392f328c2b971b2fe78u128.to_be_bytes();

    // SAFETY: the context is used by this thread only and destroyed once.
    let ctx = unsafe { PltCreateCryptoContext(1) };
    assert!(!ctx.is_null());
    let decrypt = |mut tag: [u8; 16]| {
        let mut key = [0; 16];
        let mut iv = [0; 12];
        let mut output = [0xffu8; 32];
        let mut len = 0;
        let mut packet = CIPHERTEXT;
        // SAFETY: the context is alive. The buffers are disjoint and as long
        // as the lengths say, and the output has room for a whole block more.
        let valid = unsafe {
            PltDecryptMessage(
                ctx,
                AES_GCM,
                0,
                0,
                1,
                key.as_mut_ptr(),
                16,
                iv.as_mut_ptr(),
                12,
                tag.as_mut_ptr(),
                16,
                packet.as_mut_ptr(),
                16,
                output.as_mut_ptr(),
                &mut len,
            )
        };
        (valid, len, output)
    };
    let (accepted_bad_tag, _, _) = decrypt([0; 16]);
    let (valid, len, plaintext) = decrypt(TAG);
    let (accepted_replay, _, _) = decrypt(TAG);
    // SAFETY: created above and not used again.
    unsafe { PltDestroyCryptoContext(ctx) };
    assert!(!accepted_bad_tag);
    assert!(valid);
    assert_eq!(len, 16);
    assert_eq!(&plaintext[..16], &[0; 16]);
    assert!(!accepted_replay);
}

#[test]
fn native_audio_resets_the_iv_and_verifies_padding_per_packet() {
    const AES_CBC: c_int = 1;
    const RESET_IV_AND_FINISH: c_int = 0x01 | 0x02;
    // AES-128 under a zero key of fifteen zero bytes followed by a 0x01
    // padding byte. The IV changes the first plaintext byte on each packet.
    const CIPHERTEXT: [u8; 16] = 0x58e2fccefa7e3061367f1d57a4e7455au128.to_be_bytes();
    // SAFETY: the context is used by this thread only and destroyed once.
    let ctx = unsafe { PltCreateCryptoContext(0) };
    assert!(!ctx.is_null());
    let decrypt = |mut iv: [u8; 16]| {
        let mut key = [0; 16];
        let mut packet = CIPHERTEXT;
        let mut plaintext = [0xffu8; 32];
        let mut len = 0;
        // SAFETY: the context is alive. The buffers are disjoint and as long
        // as the lengths say, and the output has room for a whole block more.
        let valid = unsafe {
            PltDecryptMessage(
                ctx,
                AES_CBC,
                RESET_IV_AND_FINISH,
                0,
                0,
                key.as_mut_ptr(),
                16,
                iv.as_mut_ptr(),
                16,
                std::ptr::null_mut(),
                0,
                packet.as_mut_ptr(),
                16,
                plaintext.as_mut_ptr(),
                &mut len,
            )
        };
        (valid, len, plaintext)
    };
    let (valid, len, first) = decrypt([0; 16]);
    let mut iv = [0; 16];
    iv[0] = 42;
    let (next_valid, next_len, next) = decrypt(iv);
    iv[15] = 1;
    let (accepted_bad_padding, _, _) = decrypt(iv);
    // SAFETY: created above and not used again.
    unsafe { PltDestroyCryptoContext(ctx) };
    assert!(valid && next_valid);
    assert_eq!((len, next_len), (15, 15));
    assert_eq!(&first[..15], &[0; 15]);
    assert_eq!(&next[..15], &iv[..15]);
    assert!(!accepted_bad_padding);
}
