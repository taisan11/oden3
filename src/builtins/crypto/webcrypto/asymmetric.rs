use super::curve448::Curve448;
use aws_lc_sys as lc;
use std::{
    mem::{MaybeUninit, forget},
    ptr::{NonNull, null, null_mut},
    slice,
};

macro_rules! owned {
    ($name:ident, $ty:ident, $free:ident) => {
        struct $name(NonNull<lc::$ty>);
        impl $name {
            fn new(ptr: *mut lc::$ty) -> Option<Self> {
                Some(Self(NonNull::new(ptr)?))
            }
            fn ptr(&self) -> *mut lc::$ty {
                self.0.as_ptr()
            }
        }
        impl Drop for $name {
            fn drop(&mut self) {
                // SAFETY: The pointer is an owned allocation of this AWS-LC type.
                unsafe { lc::$free(self.ptr()) };
            }
        }
    };
}

owned!(Key, EVP_PKEY, EVP_PKEY_free);
owned!(KeyContext, EVP_PKEY_CTX, EVP_PKEY_CTX_free);
owned!(DigestContext, EVP_MD_CTX, EVP_MD_CTX_free);
owned!(BigNum, BIGNUM, BN_clear_free);
owned!(EcKey, EC_KEY, EC_KEY_free);
owned!(EcPoint, EC_POINT, EC_POINT_free);
owned!(RsaKey, RSA, RSA_free);
owned!(Signature, ECDSA_SIG, ECDSA_SIG_free);

struct Builder(lc::CBB);

impl Drop for Builder {
    fn drop(&mut self) {
        // SAFETY: The builder was initialized successfully and is owned here.
        unsafe { lc::CBB_cleanup(&mut self.0) };
    }
}

impl Builder {
    fn encode(write: impl FnOnce(*mut lc::CBB) -> i32) -> Option<Vec<u8>> {
        let mut storage = MaybeUninit::uninit();
        // SAFETY: CBB_init initializes the storage on success. The callback
        // writes to the live builder and CBB_data borrows its resulting buffer.
        unsafe {
            if lc::CBB_init(storage.as_mut_ptr(), 256) != 1 {
                return None;
            }
            let mut builder = Self(storage.assume_init());
            if write(&mut builder.0) != 1 {
                return None;
            }
            Some(slice::from_raw_parts(lc::CBB_data(&builder.0), lc::CBB_len(&builder.0)).to_vec())
        }
    }
}

fn curve(name: &str) -> Option<(i32, usize)> {
    match name {
        "P-256" => Some((lc::NID_X9_62_prime256v1, 32)),
        "P-384" => Some((lc::NID_secp384r1, 48)),
        "P-521" => Some((lc::NID_secp521r1, 66)),
        _ => None,
    }
}

fn id(name: &str) -> Option<i32> {
    match name {
        "RSA-OAEP" | "RSA-PSS" | "RSASSA-PKCS1-V1_5" => Some(lc::EVP_PKEY_RSA),
        "ECDSA" | "ECDH" => Some(lc::EVP_PKEY_EC),
        "ED25519" => Some(lc::EVP_PKEY_ED25519),
        "X25519" => Some(lc::EVP_PKEY_X25519),
        _ => None,
    }
}

fn hash(name: &str) -> Option<*const lc::EVP_MD> {
    // SAFETY: The returned digest descriptors have static lifetime.
    unsafe {
        match name {
            "SHA-1" => Some(lc::EVP_sha1()),
            "SHA-256" => Some(lc::EVP_sha256()),
            "SHA-384" => Some(lc::EVP_sha384()),
            "SHA-512" => Some(lc::EVP_sha512()),
            "" => Some(null()),
            _ => None,
        }
    }
}

impl Key {
    fn parse(input: &[u8], private: bool) -> Option<Self> {
        let mut reader = MaybeUninit::uninit();
        // SAFETY: The cursor borrows input for the parse, and the parsed key
        // has independent storage. Reject DER with any trailing bytes.
        unsafe {
            lc::CBS_init(reader.as_mut_ptr(), input.as_ptr(), input.len());
            let mut reader = reader.assume_init();
            let key = Self::new(if private {
                lc::EVP_parse_private_key(&mut reader)
            } else {
                lc::EVP_parse_public_key(&mut reader)
            })?;
            (lc::CBS_len(&reader) == 0).then_some(key)
        }
    }

    fn der(&self, private: bool) -> Option<Vec<u8>> {
        // SAFETY: Builder::encode supplies a valid builder for this live key.
        Builder::encode(|out| unsafe {
            if private {
                lc::EVP_marshal_private_key(out, self.ptr())
            } else {
                lc::EVP_marshal_public_key(out, self.ptr())
            }
        })
    }

    fn ec_pkcs8(&self) -> Option<Vec<u8>> {
        let mut pkcs8 = MaybeUninit::uninit();
        let mut algorithm = MaybeUninit::uninit();
        let mut algorithm_oid = MaybeUninit::uninit();
        let mut private_key = MaybeUninit::uninit();
        // SAFETY: The parsed EC key owns the borrowed group. Each child
        // builder is initialized by CBB_add_asn1 before being used.
        Builder::encode(|out| unsafe {
            let ec = lc::EVP_PKEY_get0_EC_KEY(self.ptr());
            if ec.is_null() {
                return 0;
            }
            let pkcs8 = pkcs8.as_mut_ptr();
            let algorithm = algorithm.as_mut_ptr();
            let algorithm_oid = algorithm_oid.as_mut_ptr();
            let private_key = private_key.as_mut_ptr();
            let oid = c"1.2.840.10045.2.1";
            i32::from(
                lc::CBB_add_asn1(out, pkcs8, lc::CBS_ASN1_SEQUENCE as u32) == 1
                    && lc::CBB_add_asn1_uint64(pkcs8, 0) == 1
                    && lc::CBB_add_asn1(pkcs8, algorithm, lc::CBS_ASN1_SEQUENCE as u32) == 1
                    && lc::CBB_add_asn1(algorithm, algorithm_oid, lc::CBS_ASN1_OBJECT as u32) == 1
                    && lc::CBB_add_asn1_oid_from_text(
                        algorithm_oid,
                        oid.as_ptr(),
                        oid.to_bytes().len(),
                    ) == 1
                    && lc::EC_KEY_marshal_curve_name(algorithm, lc::EC_KEY_get0_group(ec)) == 1
                    && lc::CBB_add_asn1(pkcs8, private_key, lc::CBS_ASN1_OCTETSTRING as u32) == 1
                    && lc::EC_KEY_marshal_private_key(private_key, ec, 0) == 1
                    && lc::CBB_flush(out) == 1,
            )
        })
    }

    fn matches(&self, kind: i32, named_curve: &str) -> Option<()> {
        // SAFETY: The EC getters are only used on an EC key. All borrowed
        // pointers are kept within the lifetime of self.
        unsafe {
            if lc::EVP_PKEY_id(self.ptr()) != kind {
                return None;
            }
            if kind == lc::EVP_PKEY_EC {
                let ec = NonNull::new(lc::EVP_PKEY_get0_EC_KEY(self.ptr()))?;
                let group = NonNull::new(lc::EC_KEY_get0_group(ec.as_ptr()).cast_mut())?;
                if lc::EC_GROUP_get_curve_name(group.as_ptr()) != curve(named_curve)?.0
                    || lc::EC_KEY_check_key(ec.as_ptr()) != 1
                {
                    return None;
                }
            }
            Some(())
        }
    }
}

impl BigNum {
    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        // SAFETY: BN_bin2bn copies the supplied slice into a new BIGNUM.
        Self::new(unsafe { lc::BN_bin2bn(bytes.as_ptr(), bytes.len(), null_mut()) })
    }
}

pub(super) fn generate(name: &str, parameter: &str, bits: u32, exponent: &[u8]) -> Option<Vec<u8>> {
    if let Some(curve) = Curve448::from_name(name) {
        return curve.generate();
    }
    let kind = id(name)?;
    // SAFETY: The keygen context is owned throughout. For RSA, the context
    // takes ownership of the exponent only when the setter succeeds.
    unsafe {
        let ctx = KeyContext::new(lc::EVP_PKEY_CTX_new_id(kind, null_mut()))?;
        if lc::EVP_PKEY_keygen_init(ctx.ptr()) != 1 {
            return None;
        }
        if kind == lc::EVP_PKEY_EC
            && lc::EVP_PKEY_CTX_set_ec_paramgen_curve_nid(ctx.ptr(), curve(parameter)?.0) != 1
        {
            return None;
        }
        if kind == lc::EVP_PKEY_RSA {
            if !bits.is_multiple_of(128)
                || exponent.last()? & 1 == 0
                || exponent
                    .iter()
                    .skip_while(|&&byte| byte == 0)
                    .copied()
                    .eq([1])
            {
                return None;
            }
            if lc::EVP_PKEY_CTX_set_rsa_keygen_bits(ctx.ptr(), bits.try_into().ok()?) != 1 {
                return None;
            }
            let exponent = BigNum::from_bytes(exponent)?;
            if lc::EVP_PKEY_CTX_set_rsa_keygen_pubexp(ctx.ptr(), exponent.ptr()) != 1 {
                return None;
            }
            forget(exponent);
        }
        let mut key = null_mut();
        if lc::EVP_PKEY_keygen(ctx.ptr(), &mut key) != 1 {
            return None;
        }
        Key::new(key)?.der(true)
    }
}

fn raw_key(kind: i32, named_curve: &str, data: &[u8], private: bool) -> Option<Key> {
    // SAFETY: The raw constructors read the slice only for the call, and
    // the EC point/group pointers are owned by live AWS-LC objects.
    unsafe {
        if kind == lc::EVP_PKEY_ED25519 || kind == lc::EVP_PKEY_X25519 {
            return Key::new(if private {
                lc::EVP_PKEY_new_raw_private_key(kind, null_mut(), data.as_ptr(), data.len())
            } else {
                lc::EVP_PKEY_new_raw_public_key(kind, null_mut(), data.as_ptr(), data.len())
            });
        }
        if kind != lc::EVP_PKEY_EC || private {
            return None;
        }
        let ec = EcKey::new(lc::EC_KEY_new_by_curve_name(curve(named_curve)?.0))?;
        let group = lc::EC_KEY_get0_group(ec.ptr());
        let point = EcPoint::new(lc::EC_POINT_new(group))?;
        if lc::EC_POINT_oct2point(group, point.ptr(), data.as_ptr(), data.len(), null_mut()) != 1
            || lc::EC_KEY_set_public_key(ec.ptr(), point.ptr()) != 1
            || lc::EC_KEY_check_key(ec.ptr()) != 1
        {
            return None;
        }
        let key = Key::new(lc::EVP_PKEY_new())?;
        (lc::EVP_PKEY_set1_EC_KEY(key.ptr(), ec.ptr()) == 1).then_some(key)
    }
}

fn bn_bytes(bn: *const lc::BIGNUM, width: Option<usize>) -> Option<Vec<u8>> {
    if bn.is_null() {
        return None;
    }
    // SAFETY: Callers obtain bn from a live key or signature; the output
    // buffer has the exact writable length passed to BN_bn2bin_padded.
    unsafe {
        let mut result = vec![0; width.unwrap_or_else(|| lc::BN_num_bytes(bn) as usize)];
        (lc::BN_bn2bin_padded(result.as_mut_ptr(), result.len(), bn) == 1).then_some(result)
    }
}

fn raw_public(key: &Key, kind: i32, named_curve: &str) -> Option<Vec<u8>> {
    // SAFETY: The kind was checked against this live key; all pointers
    // borrowed from the key remain valid throughout encoding.
    unsafe {
        if kind == lc::EVP_PKEY_EC {
            let ec = NonNull::new(lc::EVP_PKEY_get0_EC_KEY(key.ptr()))?;
            let group = lc::EC_KEY_get0_group(ec.as_ptr());
            let point = lc::EC_KEY_get0_public_key(ec.as_ptr());
            let mut out = vec![0; 1 + curve(named_curve)?.1 * 2];
            let len = lc::EC_POINT_point2oct(
                group,
                point,
                lc::point_conversion_form_t::POINT_CONVERSION_UNCOMPRESSED,
                out.as_mut_ptr(),
                out.len(),
                null_mut(),
            );
            return (len == out.len()).then_some(out);
        }
        let mut out = vec![0; 32];
        let mut len = out.len();
        (lc::EVP_PKEY_get_raw_public_key(key.ptr(), out.as_mut_ptr(), &mut len) == 1
            && len == out.len())
        .then_some(out)
    }
}

pub(super) fn transform(
    name: &str,
    named_curve: &str,
    format: &str,
    data: &[u8],
) -> Option<Vec<u8>> {
    if let Some(curve) = Curve448::from_name(name) {
        return curve.transform(format, data);
    }
    let kind = id(name)?;
    let key = match format {
        "import-raw" => raw_key(kind, named_curve, data, false)?,
        "import-spki" | "export-raw" => Key::parse(data, false)?,
        "import-pkcs8" | "export-pkcs8" | "public-spki" => Key::parse(data, true)?,
        _ => return None,
    };
    key.matches(kind, named_curve)?;
    match format {
        "export-raw" => raw_public(&key, kind, named_curve),
        "import-pkcs8" => key.der(true),
        "export-pkcs8" => key.ec_pkcs8(),
        _ => key.der(false),
    }
}

pub(super) fn import_jwk(
    name: &str,
    named_curve: &str,
    parts: &[Vec<u8>],
    private: bool,
) -> Option<Vec<u8>> {
    if let Some(curve) = Curve448::from_name(name) {
        return curve.import_jwk(parts, private);
    }
    let kind = id(name)?;
    // SAFETY: The borrowed RSA/EC input values remain valid across the
    // copying constructors. Embedded key references are incremented by set1.
    let key = unsafe {
        match kind {
            lc::EVP_PKEY_RSA => {
                let bns = parts
                    .iter()
                    .map(|part| BigNum::from_bytes(part))
                    .collect::<Option<Vec<_>>>()?;
                let rsa = RsaKey::new(if private {
                    let [n, e, d, p, q, dp, dq, qi] = bns.as_slice() else {
                        return None;
                    };
                    lc::RSA_new_private_key(
                        n.ptr(),
                        e.ptr(),
                        d.ptr(),
                        p.ptr(),
                        q.ptr(),
                        dp.ptr(),
                        dq.ptr(),
                        qi.ptr(),
                    )
                } else {
                    let [n, e] = bns.as_slice() else { return None };
                    lc::RSA_new_public_key(n.ptr(), e.ptr())
                })?;
                let key = Key::new(lc::EVP_PKEY_new())?;
                if lc::EVP_PKEY_set1_RSA(key.ptr(), rsa.ptr()) != 1 {
                    return None;
                }
                key
            }
            lc::EVP_PKEY_EC => {
                let (x, y) = (parts.first()?, parts.get(1)?);
                let width = curve(named_curve)?.1;
                if x.len() != width || y.len() != width {
                    return None;
                }
                let mut point = vec![4];
                point.extend(x);
                point.extend(y);
                let key = raw_key(kind, named_curve, &point, false)?;
                if private {
                    let scalar = parts.get(2)?;
                    if scalar.len() != width {
                        return None;
                    }
                    let d = BigNum::from_bytes(scalar)?;
                    let ec = NonNull::new(lc::EVP_PKEY_get0_EC_KEY(key.ptr()))?;
                    if lc::EC_KEY_set_private_key(ec.as_ptr(), d.ptr()) != 1 {
                        return None;
                    }
                }
                key
            }
            _ => {
                let public = parts.first()?;
                if private {
                    let key = raw_key(kind, named_curve, parts.get(1)?, true)?;
                    if raw_public(&key, kind, named_curve)? != *public {
                        return None;
                    }
                    key
                } else {
                    raw_key(kind, named_curve, public, false)?
                }
            }
        }
    };
    key.matches(kind, named_curve)?;
    key.der(private)
}

pub(super) fn components(
    name: &str,
    named_curve: &str,
    data: &[u8],
    private: bool,
) -> Option<Vec<Vec<u8>>> {
    if let Some(curve) = Curve448::from_name(name) {
        return curve.components(data, private);
    }
    let kind = id(name)?;
    let key = Key::parse(data, private)?;
    key.matches(kind, named_curve)?;
    // SAFETY: The key outlives all borrowed pointers, and its type was
    // checked before accessing algorithm-specific fields.
    unsafe {
        match kind {
            lc::EVP_PKEY_RSA => {
                let rsa = NonNull::new(lc::EVP_PKEY_get0_RSA(key.ptr()))?.as_ptr();
                let mut out = vec![
                    bn_bytes(lc::RSA_get0_n(rsa), None)?,
                    bn_bytes(lc::RSA_get0_e(rsa), None)?,
                ];
                if private {
                    for get in [
                        lc::RSA_get0_d,
                        lc::RSA_get0_p,
                        lc::RSA_get0_q,
                        lc::RSA_get0_dmp1,
                        lc::RSA_get0_dmq1,
                        lc::RSA_get0_iqmp,
                    ] {
                        out.push(bn_bytes(get(rsa), None)?);
                    }
                }
                Some(out)
            }
            lc::EVP_PKEY_EC => {
                let width = curve(named_curve)?.1;
                let raw = raw_public(&key, kind, named_curve)?;
                let mut out = vec![raw[1..1 + width].to_vec(), raw[1 + width..].to_vec()];
                if private {
                    let ec = NonNull::new(lc::EVP_PKEY_get0_EC_KEY(key.ptr()))?;
                    out.push(bn_bytes(
                        lc::EC_KEY_get0_private_key(ec.as_ptr()),
                        Some(width),
                    )?);
                }
                Some(out)
            }
            _ => {
                let mut out = vec![raw_public(&key, kind, named_curve)?];
                if private {
                    let mut d = vec![0; 32];
                    let mut len = d.len();
                    if lc::EVP_PKEY_get_raw_private_key(key.ptr(), d.as_mut_ptr(), &mut len) != 1
                        || len != d.len()
                    {
                        return None;
                    }
                    out.push(d);
                }
                Some(out)
            }
        }
    }
}

pub(super) fn rsa_metadata(data: &[u8], private: bool) -> Option<Vec<u8>> {
    let key = Key::parse(data, private)?;
    key.matches(lc::EVP_PKEY_RSA, "")?;
    // SAFETY: The RSA borrow is valid for the lifetime of the checked key.
    unsafe {
        let rsa = NonNull::new(lc::EVP_PKEY_get0_RSA(key.ptr()))?;
        let mut out = u32::try_from(lc::EVP_PKEY_bits(key.ptr()))
            .ok()?
            .to_be_bytes()
            .to_vec();
        out.extend(bn_bytes(lc::RSA_get0_e(rsa.as_ptr()), None)?);
        Some(out)
    }
}

fn signature_der(input: &[u8], width: usize) -> Option<Vec<u8>> {
    if input.len() != 2 * width {
        return None;
    }
    let (r, s) = input.split_at(width);
    let r = BigNum::from_bytes(r)?;
    let s = BigNum::from_bytes(s)?;
    // SAFETY: The successful setter transfers ownership of both BIGNUMs.
    unsafe {
        let signature = Signature::new(lc::ECDSA_SIG_new())?;
        if lc::ECDSA_SIG_set0(signature.ptr(), r.ptr(), s.ptr()) != 1 {
            return None;
        }
        forget(r);
        forget(s);
        Builder::encode(|out| lc::ECDSA_SIG_marshal(out, signature.ptr()))
    }
}

fn valid_ed25519_point(encoded: &[u8]) -> bool {
    // The sign bit encodes x. The two order-eight y coordinates, plus
    // 0, 1 and -1, cover every point in the eight-element torsion subgroup.
    const ORDER_EIGHT: [[u8; 32]; 2] = [
        [
            0x26, 0xe8, 0x95, 0x8f, 0xc2, 0xb2, 0x27, 0xb0, 0x45, 0xc3, 0xf4, 0x89, 0xf2, 0xef,
            0x98, 0xf0, 0xd5, 0xdf, 0xac, 0x05, 0xd3, 0xc6, 0x33, 0x39, 0xb1, 0x38, 0x02, 0x88,
            0x6d, 0x53, 0xfc, 0x05,
        ],
        [
            0xc7, 0x17, 0x6a, 0x70, 0x3d, 0x4d, 0xd8, 0x4f, 0xba, 0x3c, 0x0b, 0x76, 0x0d, 0x10,
            0x67, 0x0f, 0x2a, 0x20, 0x53, 0xfa, 0x2c, 0x39, 0xcc, 0xc6, 0x4e, 0xc7, 0xfd, 0x77,
            0x92, 0xac, 0x03, 0x7a,
        ],
    ];
    let Ok(mut y) = <[u8; 32]>::try_from(encoded) else {
        return false;
    };
    y[31] &= 0x7f;
    let mut minus_one = [0xff; 32];
    minus_one[0] = 0xec;
    minus_one[31] = 0x7f;
    y.iter().rev().cmp(minus_one.iter().rev()).is_lt()
        && !(y[0] <= 1 && y[1..].iter().all(|&byte| byte == 0))
        && !ORDER_EIGHT.contains(&y)
}

pub(super) fn sign(
    name: &str,
    named_curve: &str,
    digest: &str,
    salt_length: u32,
    material: &[u8],
    input: &[u8],
    signature: Option<Vec<u8>>,
) -> Option<Vec<u8>> {
    let signing = signature.is_none();
    let key = Key::parse(material, signing)?;
    if name == "ED25519"
        && let Some(sig) = &signature
        && (sig.len() != 64
            || !valid_ed25519_point(&sig[..32])
            || !valid_ed25519_point(&raw_public(&key, lc::EVP_PKEY_ED25519, "")?))
    {
        return Some(vec![0]);
    }
    let md = hash(digest)?;
    // SAFETY: The contexts are scoped to the live key and signatures and
    // input are borrowed only during the call. The output is bounded by
    // EVP_PKEY_size (maximum size for this key).
    unsafe {
        let ctx = DigestContext::new(lc::EVP_MD_CTX_new())?;
        let mut params = null_mut();
        let init = if signing {
            lc::EVP_DigestSignInit
        } else {
            lc::EVP_DigestVerifyInit
        };
        if init(ctx.ptr(), &mut params, md, null_mut(), key.ptr()) != 1 {
            return None;
        }
        if name == "RSA-PSS"
            && (lc::EVP_PKEY_CTX_set_rsa_padding(params, lc::RSA_PKCS1_PSS_PADDING) != 1
                || lc::EVP_PKEY_CTX_set_rsa_pss_saltlen(params, salt_length.try_into().ok()?) != 1
                || lc::EVP_PKEY_CTX_set_rsa_mgf1_md(params, md) != 1)
        {
            return None;
        }
        if let Some(signature) = signature {
            let signature = if name == "ECDSA" {
                match signature_der(&signature, curve(named_curve)?.1) {
                    Some(sig) => sig,
                    None => return Some(vec![0]),
                }
            } else {
                signature
            };
            let valid = lc::EVP_DigestVerify(
                ctx.ptr(),
                signature.as_ptr(),
                signature.len(),
                input.as_ptr(),
                input.len(),
            );
            return Some(vec![u8::from(valid == 1)]);
        }
        let mut len = lc::EVP_PKEY_size(key.ptr()) as usize;
        let mut signature = vec![0; len];
        if lc::EVP_DigestSign(
            ctx.ptr(),
            signature.as_mut_ptr(),
            &mut len,
            input.as_ptr(),
            input.len(),
        ) != 1
        {
            return None;
        }
        signature.truncate(len);
        if name == "ECDSA" {
            let width = curve(named_curve)?.1;
            let sig = Signature::new(lc::ECDSA_SIG_from_bytes(
                signature.as_ptr(),
                signature.len(),
            ))?;
            let mut raw = bn_bytes(lc::ECDSA_SIG_get0_r(sig.ptr()), Some(width))?;
            raw.extend(bn_bytes(lc::ECDSA_SIG_get0_s(sig.ptr()), Some(width))?);
            return Some(raw);
        }
        Some(signature)
    }
}

pub(super) fn oaep(
    encrypt: bool,
    digest: &str,
    material: &[u8],
    label: &[u8],
    input: &[u8],
) -> Option<Vec<u8>> {
    let key = Key::parse(material, !encrypt)?;
    let digest = hash(digest)?;
    // SAFETY: Key and context remain live. The context takes ownership of
    // the allocated OAEP label only on successful set0. Output is sized
    // to the maximum for the RSA key before calling AWS-LC.
    unsafe {
        let ctx = KeyContext::new(lc::EVP_PKEY_CTX_new(key.ptr(), null_mut()))?;
        let init = if encrypt {
            lc::EVP_PKEY_encrypt_init
        } else {
            lc::EVP_PKEY_decrypt_init
        };
        let run = if encrypt {
            lc::EVP_PKEY_encrypt
        } else {
            lc::EVP_PKEY_decrypt
        };
        if init(ctx.ptr()) != 1
            || lc::EVP_PKEY_CTX_set_rsa_padding(ctx.ptr(), lc::RSA_PKCS1_OAEP_PADDING) != 1
            || lc::EVP_PKEY_CTX_set_rsa_oaep_md(ctx.ptr(), digest) != 1
            || lc::EVP_PKEY_CTX_set_rsa_mgf1_md(ctx.ptr(), digest) != 1
        {
            return None;
        }
        if !label.is_empty() {
            let copy = NonNull::new(lc::OPENSSL_memdup(label.as_ptr().cast(), label.len()))?;
            if lc::EVP_PKEY_CTX_set0_rsa_oaep_label(ctx.ptr(), copy.as_ptr().cast(), label.len())
                != 1
            {
                lc::OPENSSL_free(copy.as_ptr());
                return None;
            }
        }
        let mut len = lc::EVP_PKEY_size(key.ptr()) as usize;
        let mut out = vec![0; len];
        if run(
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

pub(super) fn derive(material: &[u8], peer: &[u8]) -> Option<Vec<u8>> {
    let key = Key::parse(material, true)?;
    let peer = Key::parse(peer, false)?;
    // SAFETY: Both keys remain live while the context references them. A
    // length query precedes derivation to provide sufficient output space.
    unsafe {
        let ctx = KeyContext::new(lc::EVP_PKEY_CTX_new(key.ptr(), null_mut()))?;
        let mut length = 0;
        if lc::EVP_PKEY_derive_init(ctx.ptr()) != 1
            || lc::EVP_PKEY_derive_set_peer(ctx.ptr(), peer.ptr()) != 1
            || lc::EVP_PKEY_derive(ctx.ptr(), null_mut(), &mut length) != 1
        {
            return None;
        }
        let mut out = vec![0; length];
        if lc::EVP_PKEY_derive(ctx.ptr(), out.as_mut_ptr(), &mut length) != 1 {
            return None;
        }
        out.truncate(length);
        Some(out)
    }
}
