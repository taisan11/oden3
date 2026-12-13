use ed448_goldilocks_plus::{
    Signature, SigningKey, VerifyingKey,
    x448::{PublicKey, StaticSecret},
};
use pkcs8::{
    AlgorithmIdentifierRef, ObjectIdentifier, PrivateKeyInfoRef,
    der::{
        Decode, Encode,
        asn1::{BitStringRef, OctetStringRef},
    },
    spki::SubjectPublicKeyInfoRef,
};
use zeroize::Zeroizing;

#[derive(Clone, Copy)]
pub(super) enum Curve448 {
    Edwards,
    Montgomery,
}

impl Curve448 {
    pub(super) fn from_name(name: &str) -> Option<Self> {
        match name {
            "ED448" => Some(Self::Edwards),
            "X448" => Some(Self::Montgomery),
            _ => None,
        }
    }

    fn algorithm(self) -> AlgorithmIdentifierRef<'static> {
        AlgorithmIdentifierRef {
            oid: match self {
                Self::Edwards => ObjectIdentifier::new_unwrap("1.3.101.113"),
                Self::Montgomery => ObjectIdentifier::new_unwrap("1.3.101.111"),
            },
            parameters: None,
        }
    }

    fn width(self) -> usize {
        match self {
            Self::Edwards => 57,
            Self::Montgomery => 56,
        }
    }

    fn public_from_private(self, secret: &[u8]) -> Option<Vec<u8>> {
        Some(match self {
            Self::Edwards => SigningKey::try_from(secret)
                .ok()?
                .verifying_key()
                .to_bytes()
                .to_vec(),
            Self::Montgomery => {
                PublicKey::from(&StaticSecret::from(<[u8; 56]>::try_from(secret).ok()?))
                    .to_bytes()
                    .to_vec()
            }
        })
    }

    fn decode_spki(self, der: &[u8]) -> Option<&[u8]> {
        let key = SubjectPublicKeyInfoRef::from_der(der).ok()?;
        let raw = key.subject_public_key.as_bytes()?;
        (key.algorithm == self.algorithm() && raw.len() == self.width()).then_some(raw)
    }

    fn encode_spki(self, raw: &[u8]) -> Option<Vec<u8>> {
        if raw.len() != self.width() {
            return None;
        }
        SubjectPublicKeyInfoRef {
            algorithm: self.algorithm(),
            subject_public_key: BitStringRef::from_bytes(raw).ok()?,
        }
        .to_der()
        .ok()
    }

    fn decode_pkcs8(self, der: &[u8]) -> Option<&[u8]> {
        let key = PrivateKeyInfoRef::from_der(der).ok()?;
        let raw = key
            .private_key
            .decode_into::<&OctetStringRef>()
            .ok()?
            .as_bytes();
        if key.algorithm != self.algorithm() || raw.len() != self.width() {
            return None;
        }
        if let Some(public) = key.public_key
            && public.as_bytes()? != self.public_from_private(raw)?
        {
            return None;
        }
        Some(raw)
    }

    fn encode_pkcs8(self, raw: &[u8]) -> Option<Vec<u8>> {
        let mut inner = Zeroizing::new([0; 59]);
        if raw.len() != self.width() {
            return None;
        }
        let inner = OctetStringRef::new(raw)
            .ok()?
            .encode_to_slice(&mut *inner)
            .ok()?;
        PrivateKeyInfoRef::new(self.algorithm(), OctetStringRef::new(inner).ok()?)
            .to_der()
            .ok()
    }

    pub(super) fn generate(self) -> Option<Vec<u8>> {
        let mut seed = Zeroizing::new([0; 57]);
        let seed = &mut seed[..self.width()];
        getrandom::fill(seed).ok()?;
        self.encode_pkcs8(seed)
    }

    pub(super) fn transform(self, format: &str, data: &[u8]) -> Option<Vec<u8>> {
        match format {
            "import-raw" => self.encode_spki(data),
            "import-spki" => self.encode_spki(self.decode_spki(data)?),
            "import-pkcs8" => self.encode_pkcs8(self.decode_pkcs8(data)?),
            "public-spki" => self.encode_spki(&self.public_from_private(self.decode_pkcs8(data)?)?),
            "export-raw" => Some(self.decode_spki(data)?.to_vec()),
            _ => None,
        }
    }

    pub(super) fn import_jwk(self, parts: &[Vec<u8>], private: bool) -> Option<Vec<u8>> {
        match (private, parts) {
            (false, [public]) => self.encode_spki(public),
            (true, [public, secret]) if *public == self.public_from_private(secret)? => {
                self.encode_pkcs8(secret)
            }
            _ => None,
        }
    }

    pub(super) fn components(self, data: &[u8], private: bool) -> Option<Vec<Vec<u8>>> {
        if private {
            let secret = self.decode_pkcs8(data)?;
            Some(vec![self.public_from_private(secret)?, secret.to_vec()])
        } else {
            Some(vec![self.decode_spki(data)?.to_vec()])
        }
    }
}

pub(super) fn sign(
    material: &[u8],
    input: &[u8],
    context: &[u8],
    sig: Option<&[u8]>,
) -> Option<Vec<u8>> {
    let curve = Curve448::Edwards;
    if context.len() > 255 {
        return None;
    }
    if let Some(sig) = sig {
        let public = curve.decode_spki(material)?.try_into().ok()?;
        let valid = VerifyingKey::from_bytes(public)
            .ok()
            .zip(Signature::from_slice(sig).ok())
            .is_some_and(|(key, sig)| key.verify_ctx(&sig, context, input).is_ok());
        Some(vec![u8::from(valid)])
    } else {
        let key = SigningKey::try_from(curve.decode_pkcs8(material)?).ok()?;
        Some(key.sign_ctx(context, input).ok()?.to_bytes().to_vec())
    }
}

pub(super) fn derive(material: &[u8], peer: &[u8]) -> Option<Vec<u8>> {
    let curve = Curve448::Montgomery;
    let secret = StaticSecret::from(<[u8; 56]>::try_from(curve.decode_pkcs8(material)?).ok()?);
    let public = PublicKey::from(<[u8; 56]>::try_from(curve.decode_spki(peer)?).ok()?);
    let shared = secret.diffie_hellman(&public);
    shared
        .was_contributory()
        .then(|| shared.as_bytes().to_vec())
}
