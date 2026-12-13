use super::{DigestContext, Key, KeyContext, lc};
use std::{
    mem::MaybeUninit,
    ptr::{null, null_mut},
};
use zeroize::Zeroizing;

#[derive(Clone, Copy)]
pub(in super::super) enum Algorithm {
    Kem(i32),
    Dsa(i32),
}

fn expanded_private(key: &Key) -> Option<Zeroizing<Vec<u8>>> {
    // SAFETY: The key is live and the buffer is sized using the getter.
    unsafe {
        let mut len = 0;
        if lc::EVP_PKEY_get_raw_private_key(key.ptr(), null_mut(), &mut len) != 1 {
            return None;
        }
        let mut out = Zeroizing::new(vec![0; len]);
        (lc::EVP_PKEY_get_raw_private_key(key.ptr(), out.as_mut_ptr(), &mut len) == 1
            && len == out.len())
        .then_some(out)
    }
}

fn exact_mldsa_private_encoding(data: &[u8]) -> Option<()> {
    fn take(input: &mut lc::CBS, tag: lc::CBS_ASN1_TAG) -> Option<lc::CBS> {
        let mut out = MaybeUninit::uninit();
        // SAFETY: The caller keeps the input bytes live for both cursors.
        unsafe { (lc::CBS_get_asn1(input, out.as_mut_ptr(), tag) == 1).then(|| out.assume_init()) }
    }

    const SEQUENCE: lc::CBS_ASN1_TAG = lc::CBS_ASN1_SEQUENCE as _;
    const OCTETS: lc::CBS_ASN1_TAG = lc::CBS_ASN1_OCTETSTRING as _;
    let mut reader = MaybeUninit::uninit();
    // SAFETY: All cursors borrow the live input and are used only here.
    unsafe {
        lc::CBS_init(reader.as_mut_ptr(), data.as_ptr(), data.len());
        let mut outer = take(&mut reader.assume_init(), SEQUENCE)?;
        take(&mut outer, lc::CBS_ASN1_INTEGER as _)?;
        take(&mut outer, SEQUENCE)?;
        let mut private = take(&mut outer, OCTETS)?;
        let mut tag = 0;
        let mut choice = MaybeUninit::uninit();
        if lc::CBS_get_any_asn1(&mut private, choice.as_mut_ptr(), &mut tag) != 1
            || lc::CBS_len(&private) != 0
        {
            return None;
        }
        if tag == SEQUENCE {
            let mut both = choice.assume_init();
            take(&mut both, OCTETS)?;
            take(&mut both, OCTETS)?;
            if lc::CBS_len(&both) != 0 {
                return None;
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn der(tag: u8, data: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        match u8::try_from(data.len()).ok().filter(|&len| len < 128) {
            Some(len) => out.push(len),
            None => {
                out.push(0x82);
                out.extend_from_slice(&u16::try_from(data.len()).unwrap().to_be_bytes());
            }
        }
        out.extend_from_slice(data);
        out
    }

    fn mldsa44_pkcs8(private: &[u8]) -> Vec<u8> {
        let mut body = vec![
            0x02, 0x01, 0x00, 0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04,
            0x03, 0x11,
        ];
        body.extend(der(0x04, private));
        der(0x30, &body)
    }

    #[test]
    fn mldsa_pkcs8_requires_matching_expanded_private_key() {
        let alg = Algorithm::named("ML-DSA-44").unwrap();
        let seed = [0x42; 32];
        let key = alg.keygen(Some(&seed)).unwrap();
        let mut expanded = expanded_private(&key).unwrap();
        let both = |expanded: &[u8]| {
            let mut body = der(0x04, &seed);
            body.extend(der(0x04, expanded));
            mldsa44_pkcs8(&der(0x30, &body))
        };
        assert_eq!(
            alg.transform("import-pkcs8", &both(&expanded)),
            Some(key.der(true))
        );
        expanded[32] ^= 1;
        assert!(alg.transform("import-pkcs8", &both(&expanded)).is_none());
    }

    #[test]
    fn mldsa_pkcs8_rejects_trailing_private_key_data() {
        let alg = Algorithm::named("ML-DSA-44").unwrap();
        let seed = [0x42; 32];
        let key = alg.keygen(Some(&seed)).unwrap();
        let expanded = expanded_private(&key).unwrap();
        let mut sequence = der(0x04, &seed);
        sequence.extend(der(0x04, &expanded));
        let mut private = der(0x30, &sequence);
        private.push(0);
        sequence.push(0);
        for trailing in [private, der(0x30, &sequence)] {
            assert!(
                alg.transform("import-pkcs8", &mldsa44_pkcs8(&trailing))
                    .is_none()
            );
        }
    }
}

impl Algorithm {
    pub(in super::super) fn named(name: &str) -> Option<Self> {
        Some(match name {
            "ML-KEM-512" => Self::Kem(lc::NID_MLKEM512),
            "ML-KEM-768" => Self::Kem(lc::NID_MLKEM768),
            "ML-KEM-1024" => Self::Kem(lc::NID_MLKEM1024),
            "ML-DSA-44" => Self::Dsa(lc::NID_MLDSA44),
            "ML-DSA-65" => Self::Dsa(lc::NID_MLDSA65),
            "ML-DSA-87" => Self::Dsa(lc::NID_MLDSA87),
            _ => return None,
        })
    }

    fn kind(self) -> i32 {
        match self {
            Self::Kem(_) => lc::EVP_PKEY_KEM,
            Self::Dsa(_) => lc::EVP_PKEY_PQDSA,
        }
    }

    fn parse(self, data: &[u8], private: bool) -> Option<Key> {
        let key = Key::parse(data, private)?;
        key.matches(self.kind(), "")?;
        // SAFETY: The key is live and its EVP type has been checked.
        unsafe {
            match self {
                Self::Kem(nid) if lc::EVP_PKEY_kem_get_type(key.ptr()) == nid => Some(key),
                Self::Dsa(nid) if lc::EVP_PKEY_pqdsa_get_type(key.ptr()) == nid => Some(key),
                _ => None,
            }
        }
    }

    fn keygen(self, seed: Option<&[u8]>) -> Option<Key> {
        // SAFETY: Both contexts and keys are owned; the seed is borrowed only
        // during key generation.
        unsafe {
            if let (Self::Dsa(nid), Some(seed)) = (self, seed) {
                return Key::new(lc::EVP_PKEY_pqdsa_new_raw_private_key(
                    nid,
                    seed.as_ptr(),
                    seed.len(),
                ));
            }
            let ctx = KeyContext::new(lc::EVP_PKEY_CTX_new_id(self.kind(), null_mut()))?;
            let params = match self {
                Self::Kem(nid) => lc::EVP_PKEY_CTX_kem_set_params(ctx.ptr(), nid),
                Self::Dsa(nid) => lc::EVP_PKEY_CTX_pqdsa_set_params(ctx.ptr(), nid),
            };
            if params != 1 || lc::EVP_PKEY_keygen_init(ctx.ptr()) != 1 {
                return None;
            }
            let mut key = null_mut();
            let ok = if let Some(seed) = seed {
                let mut len = seed.len();
                lc::EVP_PKEY_keygen_deterministic(ctx.ptr(), &mut key, seed.as_ptr(), &mut len)
            } else {
                lc::EVP_PKEY_keygen(ctx.ptr(), &mut key)
            };
            (ok == 1).then(|| Key::new(key))?
        }
    }

    pub(in super::super) fn generate(self) -> Option<Vec<u8>> {
        self.keygen(None)?.der(true)
    }

    fn raw_public(self, data: &[u8]) -> Option<Key> {
        // SAFETY: Both constructors read the input only during the call.
        unsafe {
            Key::new(match self {
                Self::Kem(nid) => {
                    lc::EVP_PKEY_kem_new_raw_public_key(nid, data.as_ptr(), data.len())
                }
                Self::Dsa(nid) => {
                    lc::EVP_PKEY_pqdsa_new_raw_public_key(nid, data.as_ptr(), data.len())
                }
            })
        }
    }

    pub(in super::super) fn transform(self, format: &str, data: &[u8]) -> Option<Option<Vec<u8>>> {
        Some(match format {
            "import-spki" | "import-raw-public" => {
                let key = if format == "import-spki" {
                    self.parse(data, false)?
                } else {
                    self.raw_public(data)?
                };
                if matches!(self, Self::Kem(_)) {
                    // SAFETY: The public key and its context are live during validation.
                    unsafe {
                        let ctx = KeyContext::new(lc::EVP_PKEY_CTX_new(key.ptr(), null_mut()))?;
                        if lc::EVP_PKEY_public_check(ctx.ptr()) != 1 {
                            return None;
                        }
                    }
                }
                Some(key.der(false)?)
            }
            "import-raw-seed" => {
                let len = if matches!(self, Self::Kem(_)) { 64 } else { 32 };
                if data.len() != len {
                    return None;
                }
                Some(self.keygen(Some(data))?.der(true)?)
            }
            "import-pkcs8" => {
                let key = self.parse(data, true)?;
                if matches!(self, Self::Dsa(_)) {
                    exact_mldsa_private_encoding(data)?;
                }
                let mut len = 0;
                // SAFETY: With a null output the getter only reports the seed length.
                if unsafe { lc::EVP_PKEY_get_private_seed(key.ptr(), null_mut(), &mut len) } != 1 {
                    return Some(None);
                }
                if matches!(self, Self::Dsa(_)) {
                    let mut seed = Zeroizing::new(vec![0; len]);
                    // SAFETY: The seed buffer has the length reported by the getter.
                    if unsafe {
                        lc::EVP_PKEY_get_private_seed(key.ptr(), seed.as_mut_ptr(), &mut len)
                    } != 1
                        || len != seed.len()
                    {
                        return None;
                    }
                    let expected = expanded_private(&self.keygen(Some(&seed))?)?;
                    let expanded = expanded_private(&key)?;
                    // SAFETY: Both buffers remain live and are compared only at equal lengths.
                    if expected.len() != expanded.len()
                        || unsafe {
                            lc::CRYPTO_memcmp(
                                expected.as_ptr().cast(),
                                expanded.as_ptr().cast(),
                                expanded.len(),
                            )
                        } != 0
                    {
                        return None;
                    }
                }
                Some(key.der(true)?)
            }
            "public-spki" => Some(self.parse(data, true)?.der(false)?),
            "export-raw-public" | "export-raw-seed" => {
                let seed = format == "export-raw-seed";
                let key = self.parse(data, seed)?;
                let get = if seed {
                    lc::EVP_PKEY_get_private_seed
                } else {
                    lc::EVP_PKEY_get_raw_public_key
                };
                // SAFETY: A null output queries the length, then the live key
                // writes to a buffer of that length.
                unsafe {
                    let mut len = 0;
                    if get(key.ptr(), null_mut(), &mut len) != 1 {
                        return None;
                    }
                    let mut out = vec![0; len];
                    (get(key.ptr(), out.as_mut_ptr(), &mut len) == 1 && len == out.len())
                        .then_some(out)
                }
            }
            _ => return None,
        })
    }

    pub(in super::super) fn signature(
        self,
        material: &[u8],
        input: &[u8],
        signature: Option<&[u8]>,
        context: &[u8],
    ) -> Option<Vec<u8>> {
        if !matches!(self, Self::Dsa(_)) || context.len() > 255 {
            return None;
        }
        let key = self.parse(material, signature.is_none())?;
        // SAFETY: The digest context owns the parameter context, and all
        // borrowed inputs remain valid for their calls.
        unsafe {
            let ctx = DigestContext::new(lc::EVP_MD_CTX_new())?;
            let mut params = null_mut();
            let init = if signature.is_some() {
                lc::EVP_DigestVerifyInit
            } else {
                lc::EVP_DigestSignInit
            };
            if init(ctx.ptr(), &mut params, null(), null_mut(), key.ptr()) != 1
                || (!context.is_empty()
                    && lc::EVP_PKEY_CTX_set1_signature_context_string(
                        params,
                        context.as_ptr(),
                        context.len(),
                    ) != 1)
            {
                return None;
            }
            if let Some(sig) = signature {
                return match lc::EVP_DigestVerify(
                    ctx.ptr(),
                    sig.as_ptr(),
                    sig.len(),
                    input.as_ptr(),
                    input.len(),
                ) {
                    1 => Some(vec![1]),
                    0 => Some(vec![0]),
                    _ => None,
                };
            }
            let mut len = lc::EVP_PKEY_size(key.ptr()).try_into().ok()?;
            let mut out = vec![0; len];
            if lc::EVP_DigestSign(
                ctx.ptr(),
                out.as_mut_ptr(),
                &mut len,
                input.as_ptr(),
                input.len(),
            ) != 1
            {
                return None;
            }
            out.truncate(len);
            Some(out)
        }
    }

    pub(in super::super) fn kem(
        self,
        material: &[u8],
        ciphertext: Option<&[u8]>,
    ) -> Option<Vec<u8>> {
        if !matches!(self, Self::Kem(_)) {
            return None;
        }
        let key = self.parse(material, ciphertext.is_some())?;
        let mut secret_len = 32;
        let mut out = vec![0; secret_len];
        // SAFETY: The context and key stay live, and output buffers are sized
        // for the 32-byte ML-KEM secret and the queried ciphertext length.
        unsafe {
            let ctx = KeyContext::new(lc::EVP_PKEY_CTX_new(key.ptr(), null_mut()))?;
            if let Some(ciphertext) = ciphertext {
                return (lc::EVP_PKEY_decapsulate(
                    ctx.ptr(),
                    out.as_mut_ptr(),
                    &mut secret_len,
                    ciphertext.as_ptr(),
                    ciphertext.len(),
                ) == 1
                    && secret_len == out.len())
                .then_some(out);
            }
            let mut len = 0;
            if lc::EVP_PKEY_encapsulate(
                ctx.ptr(),
                null_mut(),
                &mut len,
                null_mut(),
                &mut secret_len,
            ) != 1
                || secret_len != out.len()
            {
                return None;
            }
            out.resize(secret_len + len, 0);
            let (shared, encrypted) = out.split_at_mut(secret_len);
            (lc::EVP_PKEY_encapsulate(
                ctx.ptr(),
                encrypted.as_mut_ptr(),
                &mut len,
                shared.as_mut_ptr(),
                &mut secret_len,
            ) == 1
                && secret_len == 32
                && out.len() == secret_len + len)
                .then_some(out)
        }
    }
}
