use super::{ByteResult, byte_job};
use crate::{
    Runtime,
    host::{bytes, string},
};
use hmac::{Hmac, Mac};
use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use std::collections::HashMap;
use subtle::ConstantTimeEq;
use v8::{Local, PinScope, Value};

mod webcrypto;

macro_rules! hashes {
    ($($name:ident, $mac:ident, $id:literal);* $(;)?) => {
        enum Hash { $($name($name), $mac(Hmac<$name>),)* }
        impl Hash {
            fn new(algorithm: &str, key: Option<&[u8]>) -> Option<Self> {
                match algorithm {
                    $($id => Some(match key {
                        None => Self::$name($name::new()),
                        Some(key) => Self::$mac(Hmac::<$name>::new_from_slice(key).ok()?),
                    }),)*
                    _ => None,
                }
            }
            fn update(&mut self, data: &[u8]) {
                match self { $(Self::$name(hash) => hash.update(data), Self::$mac(hash) => hash.update(data),)* }
            }
            fn digest(self) -> Vec<u8> {
                match self {
                    $(Self::$name(hash) => hash.finalize().to_vec(),
                    Self::$mac(hash) => hash.finalize().into_bytes().to_vec(),)*
                }
            }
        }
        fn derive(algorithm: &str, password: &[u8], salt: &[u8], rounds: u32, out: &mut [u8]) -> bool {
            match algorithm {
                $($id => pbkdf2::pbkdf2_hmac::<$name>(password, salt, rounds, out),)*
                _ => return false,
            }
            true
        }
    };
}
hashes!(Md5, HmacMd5, "md5"; Sha1, HmacSha1, "sha1"; Sha256, HmacSha256, "sha256"; Sha512, HmacSha512, "sha512");

#[derive(Default)]
pub struct Crypto {
    next: u32,
    hashes: HashMap<u32, Hash>,
}

fn random(size: usize) -> ByteResult {
    let mut out = Vec::new();
    out.try_reserve_exact(size)
        .map_err(|error| ("ERR_OPERATION_FAILED", error.to_string()))?;
    out.resize(size, 0);
    getrandom::fill(&mut out).map_err(|error| ("ERR_OPERATION_FAILED", error.to_string()))?;
    Ok(out)
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = string(scope, args.get(1))?;
    let value = args.get(2);
    match op.as_str() {
        "new" => {
            let algorithm = string(scope, value)?;
            let key = args.get(3);
            let key = if key.is_undefined() {
                None
            } else {
                Some(bytes(scope, key)?)
            };
            let Some(hash) = Hash::new(&algorithm, key.as_deref()) else {
                return Some(v8::null(scope).into());
            };
            let crypto = &mut scope.get_slot_mut::<Runtime>()?.crypto;
            let id = crypto.next;
            crypto.next = id.checked_add(1)?;
            crypto.hashes.insert(id, hash);
            Some(v8::Integer::new_from_unsigned(scope, id).into())
        }
        "update" | "digest" | "drop" => {
            let id = value.uint32_value(scope)?;
            let data = if op == "update" {
                Some(bytes(scope, args.get(3))?)
            } else {
                None
            };
            let hashes = &mut scope.get_slot_mut::<Runtime>()?.crypto.hashes;
            if let Some(data) = data {
                hashes.get_mut(&id)?.update(&data);
            } else if let Some(hash) = hashes.remove(&id)
                && op == "digest"
            {
                return crate::host::byte_array(scope, hash.digest());
            }
            None
        }
        "equal" => {
            let left = bytes(scope, value)?;
            let right = bytes(scope, args.get(3))?;
            Some(v8::Boolean::new(scope, bool::from(left.ct_eq(&right))).into())
        }
        "subtleCopy" => {
            let data = bytes(scope, value)?;
            crate::host::byte_array(scope, data)
        }
        "random" => {
            let size = value.uint32_value(scope)? as usize;
            byte_job(scope, args.get(3).is_true(), move || random(size))
        }
        "pbkdf2" | "scrypt" => {
            let asynchronous = value.is_true();
            let password = bytes(scope, args.get(3))?;
            let salt = bytes(scope, args.get(4))?;
            let length = args.get(5).uint32_value(scope)? as usize;
            let rounds = args.get(6).uint32_value(scope)?;
            let (algorithm, r, p) = if op == "pbkdf2" {
                (Some(string(scope, args.get(7))?), 0, 0)
            } else {
                (
                    None,
                    args.get(7).uint32_value(scope)?,
                    args.get(8).uint32_value(scope)?,
                )
            };
            byte_job(scope, asynchronous, move || {
                let mut key = Vec::new();
                key.try_reserve_exact(length)
                    .map_err(|error| ("ERR_OPERATION_FAILED", error.to_string()))?;
                key.resize(length, 0);
                if let Some(algorithm) = algorithm {
                    if !derive(&algorithm, &password, &salt, rounds, &mut key) {
                        return Err(("ERR_CRYPTO_INVALID_DIGEST", "Invalid digest".into()));
                    }
                } else {
                    let invalid = |_| {
                        (
                            "ERR_CRYPTO_INVALID_SCRYPT_PARAMS",
                            "Invalid scrypt params".into(),
                        )
                    };
                    let params = scrypt::Params::new(rounds as u8, r, p, 32).map_err(invalid)?;
                    if !key.is_empty() {
                        scrypt::scrypt(&password, &salt, &params, &mut key).map_err(|_| {
                            (
                                "ERR_CRYPTO_INVALID_SCRYPT_PARAMS",
                                "Invalid scrypt key length".into(),
                            )
                        })?;
                    }
                }
                Ok(key)
            })
        }
        _ => webcrypto::dispatch(scope, args, &op),
    }
}
