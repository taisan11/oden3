use super::super::{ByteResult, blocking_job, byte_job, byte_result};
use crate::host::{bytes, string};
use aws_lc_rs::{digest, hkdf, hmac, pbkdf2};
use aws_lc_sys as lc;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use std::{
    mem::{MaybeUninit, size_of},
    num::NonZeroU32,
    ptr::{NonNull, null, null_mut},
};
use v8::{Local, PinScope, Value};

mod asymmetric;
mod curve448;

use asymmetric::pqc;

struct CipherContext(NonNull<lc::EVP_CIPHER_CTX>);

impl Drop for CipherContext {
    fn drop(&mut self) {
        // SAFETY: This context was allocated by EVP_CIPHER_CTX_new and is owned here.
        unsafe { lc::EVP_CIPHER_CTX_free(self.0.as_ptr()) };
    }
}

fn cipher(
    mode: &str,
    encrypt: bool,
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    tag_len: usize,
    input: &[u8],
) -> Option<Vec<u8>> {
    let gcm = mode == "AES-GCM";
    let (input, tag) = if gcm && !encrypt {
        input.split_at_checked(input.len().checked_sub(tag_len)?)?
    } else {
        (input, &[][..])
    };
    let input_len = i32::try_from(input.len()).ok()?;
    let iv_len = i32::try_from(iv.len()).ok()?;
    let aad_len = i32::try_from(aad.len()).ok()?;
    let tag_len = i32::try_from(tag_len).ok()?;
    let mut out = vec![0; input.len().checked_add(32)?];
    let mut len = 0;
    let mut tail = 0;
    let enc = i32::from(encrypt);

    // SAFETY: Key and IV lengths match the selected cipher (GCM sets its IV
    // length explicitly). All pointers are live for the calls, and the output
    // has room for input plus a full block and the authentication tag.
    unsafe {
        let algorithm = match (mode, key.len()) {
            ("AES-CBC", 16) => lc::EVP_aes_128_cbc(),
            ("AES-CBC", 24) => lc::EVP_aes_192_cbc(),
            ("AES-CBC", 32) => lc::EVP_aes_256_cbc(),
            ("AES-CTR", 16) => lc::EVP_aes_128_ctr(),
            ("AES-CTR", 24) => lc::EVP_aes_192_ctr(),
            ("AES-CTR", 32) => lc::EVP_aes_256_ctr(),
            ("AES-GCM", 16) => lc::EVP_aes_128_gcm(),
            ("AES-GCM", 24) => lc::EVP_aes_192_gcm(),
            ("AES-GCM", 32) => lc::EVP_aes_256_gcm(),
            _ => return None,
        };
        if (gcm && (iv.is_empty() || !(4..=16).contains(&tag_len))) || (!gcm && iv.len() != 16) {
            return None;
        }
        let context = CipherContext(NonNull::new(lc::EVP_CIPHER_CTX_new())?);
        let ctx = context.0.as_ptr();
        if lc::EVP_CipherInit_ex(ctx, algorithm, null_mut(), null(), null(), enc) != 1
            || (gcm
                && lc::EVP_CIPHER_CTX_ctrl(ctx, lc::EVP_CTRL_GCM_SET_IVLEN, iv_len, null_mut())
                    != 1)
            || lc::EVP_CipherInit_ex(ctx, null(), null_mut(), key.as_ptr(), iv.as_ptr(), enc) != 1
            || (gcm
                && !aad.is_empty()
                && lc::EVP_CipherUpdate(ctx, null_mut(), &mut len, aad.as_ptr(), aad_len) != 1)
            || lc::EVP_CipherUpdate(ctx, out.as_mut_ptr(), &mut len, input.as_ptr(), input_len) != 1
        {
            return None;
        }
        if gcm && !encrypt {
            let mut expected = [0u8; 16];
            expected[..tag.len()].copy_from_slice(tag);
            if lc::EVP_CIPHER_CTX_ctrl(
                ctx,
                lc::EVP_CTRL_GCM_SET_TAG,
                tag_len,
                expected.as_mut_ptr().cast(),
            ) != 1
            {
                return None;
            }
        }
        let len = usize::try_from(len).ok()?;
        if lc::EVP_CipherFinal_ex(ctx, out.get_mut(len..)?.as_mut_ptr(), &mut tail) != 1 {
            return None;
        }
        let mut written = len + usize::try_from(tail).ok()?;
        if gcm && encrypt {
            if lc::EVP_CIPHER_CTX_ctrl(
                ctx,
                lc::EVP_CTRL_GCM_GET_TAG,
                tag_len,
                out.get_mut(written..)?.as_mut_ptr().cast(),
            ) != 1
            {
                return None;
            }
            written += tag_len as usize;
        }
        out.truncate(written);
        Some(out)
    }
}

fn ctr(key: &[u8], counter: &[u8], bits: u32, input: &[u8]) -> Option<Vec<u8>> {
    if !(1..=128).contains(&bits) {
        return None;
    }
    let initial = u128::from_be_bytes(counter.try_into().ok()?);
    let blocks = input.len().div_ceil(16) as u128;
    let mask = u128::MAX >> (128 - bits);
    if blocks.saturating_sub(1) > mask {
        return None;
    }
    let until_wrap = mask - (initial & mask);
    if blocks.saturating_sub(1) <= until_wrap {
        return cipher("AES-CTR", true, key, counter, &[], 0, input);
    }
    let split = usize::try_from(until_wrap + 1).ok()?.checked_mul(16)?;
    let (head, tail) = input.split_at_checked(split)?;
    let mut output = cipher("AES-CTR", true, key, counter, &[], 0, head)?;
    let next = (initial & !mask).to_be_bytes();
    output.extend(cipher("AES-CTR", true, key, &next, &[], 0, tail)?);
    Some(output)
}

struct AesSchedule(MaybeUninit<lc::AES_KEY>);

impl Drop for AesSchedule {
    fn drop(&mut self) {
        // SAFETY: The pointer is valid for the entire writable schedule storage.
        unsafe { lc::OPENSSL_cleanse(self.0.as_mut_ptr().cast(), size_of::<lc::AES_KEY>()) };
    }
}

fn kw(wrap: bool, key: &[u8], input: &[u8]) -> Option<Vec<u8>> {
    if !matches!(key.len(), 16 | 24 | 32)
        || input.len() < if wrap { 16 } else { 24 }
        || !input.len().is_multiple_of(8)
    {
        return None;
    }
    let mut schedule = AesSchedule(MaybeUninit::uninit());
    let mut out = vec![
        0;
        if wrap {
            input.len().checked_add(8)?
        } else {
            input.len() - 8
        }
    ];
    // SAFETY: The schedule is only read by AWS-LC after successful initialization.
    // Buffers do not overlap and have the lengths required by AES_{un,}wrap_key.
    let set_key: unsafe extern "C" fn(_, _, _) -> _ = if wrap {
        lc::AES_set_encrypt_key
    } else {
        lc::AES_set_decrypt_key
    };
    let apply: unsafe extern "C" fn(_, _, _, _, _) -> _ = if wrap {
        lc::AES_wrap_key
    } else {
        lc::AES_unwrap_key
    };
    let len = unsafe {
        let schedule = schedule.0.as_mut_ptr();
        if set_key(key.as_ptr(), (key.len() * 8) as u32, schedule) != 0 {
            return None;
        }
        apply(
            schedule,
            null(),
            out.as_mut_ptr(),
            input.as_ptr(),
            input.len(),
        )
    };
    (usize::try_from(len).ok()? == out.len()).then_some(out)
}

fn digest_algorithm(name: &str) -> Option<&'static digest::Algorithm> {
    match name {
        "SHA-1" => Some(&digest::SHA1_FOR_LEGACY_USE_ONLY),
        "SHA-256" => Some(&digest::SHA256),
        "SHA-384" => Some(&digest::SHA384),
        "SHA-512" => Some(&digest::SHA512),
        _ => None,
    }
}

fn hmac_algorithm(name: &str) -> Option<hmac::Algorithm> {
    match name {
        "SHA-1" => Some(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY),
        "SHA-256" => Some(hmac::HMAC_SHA256),
        "SHA-384" => Some(hmac::HMAC_SHA384),
        "SHA-512" => Some(hmac::HMAC_SHA512),
        _ => None,
    }
}

fn result(value: Option<Vec<u8>>) -> ByteResult {
    value.ok_or(("ERR_OPERATION_FAILED", "Web Crypto operation failed".into()))
}

struct OutputLength(usize);

impl hkdf::KeyType for OutputLength {
    fn len(&self) -> usize {
        self.0
    }
}

fn derive(
    mode: &str,
    hash: &str,
    key: &[u8],
    salt: &[u8],
    info: &[u8],
    iterations: u32,
    length: usize,
) -> Option<Vec<u8>> {
    if mode == "HKDF" {
        let algorithm = match hash {
            "SHA-1" => hkdf::HKDF_SHA1_FOR_LEGACY_USE_ONLY,
            "SHA-256" => hkdf::HKDF_SHA256,
            "SHA-384" => hkdf::HKDF_SHA384,
            "SHA-512" => hkdf::HKDF_SHA512,
            _ => return None,
        };
        let prk = hkdf::Salt::new(algorithm, salt).extract(key);
        let info = [info];
        let okm = prk.expand(&info, OutputLength(length)).ok()?;
        let mut out = vec![0; length];
        okm.fill(&mut out).ok()?;
        return Some(out);
    }
    let algorithm = match hash {
        "SHA-1" => pbkdf2::PBKDF2_HMAC_SHA1,
        "SHA-256" => pbkdf2::PBKDF2_HMAC_SHA256,
        "SHA-384" => pbkdf2::PBKDF2_HMAC_SHA384,
        "SHA-512" => pbkdf2::PBKDF2_HMAC_SHA512,
        _ => return None,
    };
    let iterations = NonZeroU32::new(iterations)?;
    let mut out = Vec::new();
    out.try_reserve_exact(length).ok()?;
    out.resize(length, 0);
    pbkdf2::derive(algorithm, iterations, salt, key, &mut out);
    Some(out)
}

fn material_job<'s>(
    scope: &mut PinScope<'s, '_>,
    job: impl FnOnce() -> ByteResult + Send + 'static,
) -> Option<Local<'s, Value>> {
    blocking_job(scope, true, job, |scope, result| {
        Some(match byte_result(scope, result)? {
            Ok(bytes) => {
                let wrapper = v8::Object::with_prototype_and_properties(
                    scope,
                    v8::null(scope).into(),
                    &[],
                    &[],
                );
                let key = v8::Private::for_api(scope, v8::String::new(scope, "webCryptoMaterial"));
                wrapper.set_private(scope, key, bytes)?;
                wrapper.set_integrity_level(scope, v8::IntegrityLevel::Frozen)?;
                Ok(wrapper.into())
            }
            Err(error) => Err(error),
        })
    })
}

pub(super) fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    op: &str,
) -> Option<Local<'s, Value>> {
    match op {
        "subtleMaterial" => {
            let wrapper: Local<v8::Object> = args.get(2).try_into().ok()?;
            let key = v8::Private::for_api(scope, v8::String::new(scope, "webCryptoMaterial"));
            let bytes = wrapper.get_private(scope, key)?;
            wrapper.delete_private(scope, key)?;
            Some(bytes)
        }
        "subtleBase64Decode" => {
            let input = string(scope, args.get(2))?;
            crate::host::byte_array(scope, URL_SAFE_NO_PAD.decode(input).ok()?)
        }
        "subtleBase64Encode" => {
            let input = bytes(scope, args.get(2))?;
            Some(crate::js_string(scope, &URL_SAFE_NO_PAD.encode(input)))
        }
        "subtleDecodeJson" => {
            let input = bytes(scope, args.get(2))?;
            Some(crate::js_string(scope, std::str::from_utf8(&input).ok()?))
        }
        "subtleGeneratePair" => {
            let name = string(scope, args.get(2))?;
            let param = string(scope, args.get(3))?;
            let bits = args.get(4).uint32_value(scope)?;
            let exponent = bytes(scope, args.get(5))?;
            material_job(scope, move || {
                result(match pqc::Algorithm::named(&name) {
                    Some(algorithm) => algorithm.generate(),
                    None => asymmetric::generate(&name, &param, bits, &exponent),
                })
            })
        }
        "subtleTransformKey" => {
            let name = string(scope, args.get(2))?;
            let curve = string(scope, args.get(3))?;
            let format = string(scope, args.get(4))?;
            let input = bytes(scope, args.get(5))?;
            if let Some(algorithm) = pqc::Algorithm::named(&name) {
                return match algorithm.transform(&format, &input)? {
                    Some(output) => crate::host::byte_array(scope, output),
                    None => Some(v8::null(scope).into()),
                };
            }
            crate::host::byte_array(
                scope,
                asymmetric::transform(&name, &curve, &format, &input)?,
            )
        }
        "subtleRsaMetadata" => {
            let input = bytes(scope, args.get(2))?;
            crate::host::byte_array(
                scope,
                asymmetric::rsa_metadata(&input, args.get(3).is_true())?,
            )
        }
        "subtleImportJwk" => {
            let name = string(scope, args.get(2))?;
            let curve = string(scope, args.get(3))?;
            let private = args.get(4).is_true();
            let parts: Local<v8::Array> = args.get(5).try_into().ok()?;
            let parts = (0..parts.length())
                .map(|index| {
                    let value = parts.get_index(scope, index)?;
                    bytes(scope, value)
                })
                .collect::<Option<Vec<_>>>()?;
            crate::host::byte_array(
                scope,
                asymmetric::import_jwk(&name, &curve, &parts, private)?,
            )
        }
        "subtleExportJwk" => {
            let name = string(scope, args.get(2))?;
            let curve = string(scope, args.get(3))?;
            let private = args.get(4).is_true();
            let input = bytes(scope, args.get(5))?;
            let parts = asymmetric::components(&name, &curve, &input, private)?;
            let values: Vec<_> = parts
                .iter()
                .map(|part| crate::js_string(scope, &URL_SAFE_NO_PAD.encode(part)))
                .collect();
            Some(v8::Array::new_with_elements(scope, &values).into())
        }
        "subtleAsymmetricSign" => {
            let name = string(scope, args.get(2))?;
            let curve = string(scope, args.get(3))?;
            let digest = string(scope, args.get(4))?;
            let salt_length = args.get(5).uint32_value(scope)?;
            let material = bytes(scope, args.get(6))?;
            let input = bytes(scope, args.get(7))?;
            let signature = if args.get(8).is_undefined() {
                None
            } else {
                Some(bytes(scope, args.get(8))?)
            };
            let context = bytes(scope, args.get(9))?;
            byte_job(scope, true, move || {
                if let Some(algorithm) = pqc::Algorithm::named(&name) {
                    return result(algorithm.signature(
                        &material,
                        &input,
                        signature.as_deref(),
                        &context,
                    ));
                }
                if name == "ED448" {
                    return result(curve448::sign(
                        &material,
                        &input,
                        &context,
                        signature.as_deref(),
                    ));
                }
                result(asymmetric::sign(
                    &name,
                    &curve,
                    &digest,
                    salt_length,
                    &material,
                    &input,
                    signature,
                ))
            })
        }
        "subtleKem" => {
            let algorithm = pqc::Algorithm::named(&string(scope, args.get(2))?)?;
            let material = bytes(scope, args.get(3))?;
            let ciphertext = if args.get(4).is_undefined() {
                None
            } else {
                Some(bytes(scope, args.get(4))?)
            };
            material_job(scope, move || {
                result(algorithm.kem(&material, ciphertext.as_deref()))
            })
        }
        "subtleOaep" => {
            let encrypt = args.get(2).is_true();
            let digest = string(scope, args.get(3))?;
            let material = bytes(scope, args.get(4))?;
            let label = bytes(scope, args.get(5))?;
            let input = bytes(scope, args.get(6))?;
            material_job(scope, move || {
                result(asymmetric::oaep(
                    encrypt, &digest, &material, &label, &input,
                ))
            })
        }
        "subtleAgree" => {
            let name = string(scope, args.get(2))?;
            let material = bytes(scope, args.get(3))?;
            let peer = bytes(scope, args.get(4))?;
            material_job(scope, move || {
                result(if name == "X448" {
                    curve448::derive(&material, &peer)
                } else {
                    asymmetric::derive(&material, &peer)
                })
            })
        }
        "subtleDigest" => {
            let name = string(scope, args.get(2))?;
            let algorithm = digest_algorithm(&name)?;
            let data = bytes(scope, args.get(3))?;
            byte_job(scope, true, move || {
                Ok(digest::digest(algorithm, &data).as_ref().to_vec())
            })
        }
        "subtleAes" => {
            let encrypt = args.get(2).is_true();
            let key = bytes(scope, args.get(3))?;
            let iv = bytes(scope, args.get(4))?;
            let aad = bytes(scope, args.get(5))?;
            let data = bytes(scope, args.get(6))?;
            let mode = string(scope, args.get(7))?;
            let length = args.get(8).uint32_value(scope)?;
            material_job(scope, move || {
                result(match mode.as_str() {
                    "AES-CTR" => ctr(&key, &iv, length, &data),
                    "AES-KW" => kw(encrypt, &key, &data),
                    _ => cipher(&mode, encrypt, &key, &iv, &aad, length as usize, &data),
                })
            })
        }
        "subtleHmac" => {
            let name = string(scope, args.get(2))?;
            let algorithm = hmac_algorithm(&name)?;
            let key = bytes(scope, args.get(3))?;
            let data = bytes(scope, args.get(4))?;
            let signature = if args.get(5).is_undefined() {
                None
            } else {
                Some(bytes(scope, args.get(5))?)
            };
            byte_job(scope, true, move || {
                let key = hmac::Key::new(algorithm, &key);
                Ok(match signature {
                    Some(signature) => {
                        vec![u8::from(hmac::verify(&key, &data, &signature).is_ok())]
                    }
                    None => hmac::sign(&key, &data).as_ref().to_vec(),
                })
            })
        }
        "subtleKdf" => {
            let mode = string(scope, args.get(2))?;
            let hash = string(scope, args.get(3))?;
            let key = bytes(scope, args.get(4))?;
            let salt = bytes(scope, args.get(5))?;
            let info = bytes(scope, args.get(6))?;
            let iterations = args.get(7).uint32_value(scope)?;
            let length = args.get(8).uint32_value(scope)? as usize;
            material_job(scope, move || {
                result(derive(&mode, &hash, &key, &salt, &info, iterations, length))
            })
        }
        _ => None,
    }
}
