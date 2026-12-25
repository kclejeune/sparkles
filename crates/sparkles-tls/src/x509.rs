//! The parts of an X.509 certificate that name its holder and say how its key is kept:
//! the subject, the subject alternative names of CAC, PIV and Kerberos profiles, the
//! extended key usages and the certificate policies.
//!
//! Nothing here verifies a certificate. rustls checks the chain and the holder's
//! possession of the key first ([`crate::client_auth`]).

use crate::der::{self, Malformed, Reader, explicit};
use sha2::{Digest, Sha256};
use std::fmt;
use std::str::FromStr;

/// `id-kp-clientAuth`, which every client certificate that names a principal must list.
pub const CLIENT_AUTH: &str = "1.3.6.1.5.5.7.3.2";
/// Microsoft's `id-kp-smartcardLogon`.
pub const SMARTCARD_LOGON: &str = "1.3.6.1.4.1.311.20.2.2";
/// `id-pkinit-KPClientAuth` (RFC 4556).
pub const PKINIT_CLIENT_AUTH: &str = "1.3.6.1.5.2.3.4";
/// `id-PIV-cardAuth` (FIPS 201).
pub const PIV_CARD_AUTH: &str = "2.16.840.1.101.3.6.8";

const MS_UPN: &str = "1.3.6.1.4.1.311.20.2.3";
const PKINIT_SAN: &str = "1.3.6.1.5.2.2";
const FASC_N: &str = "2.16.840.1.101.3.6.6";
const ANY_POLICY: &str = "2.5.29.32.0";
const RSA_ENCRYPTION: &str = "1.2.840.113549.1.1.1";
const EC_PUBLIC_KEY: &str = "1.2.840.10045.2.1";
const COMMON_NAME: &str = "2.5.4.3";
const SERIAL_NUMBER: &str = "2.5.4.5";

/// The agency code of the Department of Defense in a FASC-N, whose person identifier is
/// then the EDIPI.
const DOD_AGENCY: &str = "9700";

/// The longest principal name a certificate may give, in bytes.
const MAX_NAME: usize = 256;

pub use crate::der::is_oid;

/// The object identifier of an extended key usage given by name or in dotted form.
pub fn extended_key_usage(s: &str) -> Option<String> {
    Some(
        match s {
            "client-auth" => CLIENT_AUTH,
            "smartcard-logon" => SMARTCARD_LOGON,
            "pkinit-client-auth" => PKINIT_CLIENT_AUTH,
            "piv-card-auth" => PIV_CARD_AUTH,
            _ if is_oid(s) => s,
            _ => return None,
        }
        .to_string(),
    )
}

/// One attribute of the subject: its type and its value (`None`: not text).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Attribute {
    oid: String,
    text: Option<String>,
    raw: Vec<u8>,
}

/// What a certificate says about its holder and its key.
#[derive(Clone, Debug)]
pub struct Certificate {
    /// SHA-256 of the `SubjectPublicKeyInfo`
    pub spki_sha256: [u8; 32],
    /// the issuer's and the subject's names in DER, which link a chain
    issuer: Vec<u8>,
    subject_der: Vec<u8>,
    subject: Vec<Vec<Attribute>>,
    /// Unix seconds
    pub not_after: i64,
    /// the size of an RSA key's modulus; `None` for other keys
    pub rsa_bits: Option<usize>,
    /// the curve of an elliptic-curve key, as an object identifier
    pub curve: Option<String>,
    pub extended_key_usages: Vec<String>,
    pub policies: Vec<String>,
    dns: Vec<String>,
    emails: Vec<String>,
    uris: Vec<String>,
    upns: Vec<String>,
    kerberos: Vec<String>,
    fasc_ns: Vec<Vec<u8>>,
}

impl Certificate {
    pub fn parse(der: &[u8]) -> Result<Certificate, Malformed> {
        let mut cert = Reader::new(der, "certificate").enter(der::SEQUENCE)?;
        let mut tbs = cert.enter(der::SEQUENCE)?;
        tbs.optional(explicit(0))?; // version
        tbs.expect(der::INTEGER)?; // serial number
        tbs.expect(der::SEQUENCE)?; // signature algorithm
        let issuer = tbs.expect(der::SEQUENCE)?;
        let mut validity = tbs.enter(der::SEQUENCE)?;
        validity.any()?;
        let not_after = der::time(validity.any()?).ok_or(Malformed("certificate validity"))?;
        let subject = tbs.expect(der::SEQUENCE)?;
        let spki = tbs.expect(der::SEQUENCE)?;
        let mut c = Certificate {
            spki_sha256: Sha256::digest(spki.raw).into(),
            issuer: issuer.raw.to_vec(),
            subject_der: subject.raw.to_vec(),
            subject: name(subject.value)?,
            not_after,
            rsa_bits: rsa_bits(spki.value)?,
            curve: curve(spki.value)?,
            extended_key_usages: Vec::new(),
            policies: Vec::new(),
            dns: Vec::new(),
            emails: Vec::new(),
            uris: Vec::new(),
            upns: Vec::new(),
            kerberos: Vec::new(),
            fasc_ns: Vec::new(),
        };
        tbs.optional(0x81)?; // issuerUniqueID
        tbs.optional(0x82)?; // subjectUniqueID
        if let Some(ext) = tbs.optional(explicit(3))? {
            let mut all = Reader::new(ext.value, "certificate extensions").enter(der::SEQUENCE)?;
            let mut seen = Vec::new();
            while !all.is_empty() {
                let mut e = all.enter(der::SEQUENCE)?;
                let id = oid(&mut e)?;
                e.optional(der::BOOLEAN)?;
                let value = e.expect(der::OCTET_STRING)?.value;
                if seen.contains(&id) {
                    return Err(Malformed("certificate extensions"));
                }
                c.extension(&id, value)?;
                seen.push(id);
            }
        }
        Ok(c)
    }

    fn extension(&mut self, id: &str, value: &[u8]) -> Result<(), Malformed> {
        match id {
            "2.5.29.37" => {
                let mut r = Reader::new(value, "extended key usage").enter(der::SEQUENCE)?;
                while !r.is_empty() {
                    self.extended_key_usages.push(oid(&mut r)?);
                }
            }
            "2.5.29.32" => {
                let mut r = Reader::new(value, "certificate policies").enter(der::SEQUENCE)?;
                while !r.is_empty() {
                    self.policies.push(oid(&mut r.enter(der::SEQUENCE)?)?);
                }
            }
            "2.5.29.17" => {
                let mut r = Reader::new(value, "subject alternative name").enter(der::SEQUENCE)?;
                while !r.is_empty() {
                    self.general_name(r.any()?)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn general_name(&mut self, n: der::Tlv<'_>) -> Result<(), Malformed> {
        let what = Malformed("subject alternative name");
        let ascii = |v: &[u8]| der::ascii(v).ok_or(what);
        match n.tag {
            0x81 => self.emails.push(ascii(n.value)?),
            0x82 => self.dns.push(ascii(n.value)?),
            0x86 => self.uris.push(ascii(n.value)?),
            // otherName: the type, then the value under an explicit tag
            0xa0 => {
                let mut r = Reader::new(n.value, "subject alternative name");
                let id = oid(&mut r)?;
                let mut value = r.enter(explicit(0))?;
                match id.as_str() {
                    MS_UPN => self.upns.push(der::text(value.any()?).ok_or(what)?),
                    FASC_N => self
                        .fasc_ns
                        .push(value.expect(der::OCTET_STRING)?.value.to_vec()),
                    PKINIT_SAN => self.kerberos.push(kerberos_name(value)?),
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The subject as RFC 4514 writes it, the most specific name first.
    pub fn subject(&self) -> String {
        let rdns: Vec<String> = self
            .subject
            .iter()
            .rev()
            .map(|rdn| {
                let parts: Vec<String> = rdn.iter().map(attribute).collect();
                parts.join("+")
            })
            .collect();
        rdns.join(",")
    }

    fn attributes(&self, oid: &str) -> Vec<String> {
        self.subject
            .iter()
            .flatten()
            .filter(|a| a.oid == oid)
            .filter_map(|a| a.text.clone())
            .collect()
    }

    /// Every distinct value the certificate has for `s`.
    pub fn values(&self, s: Selector) -> Result<Vec<String>, Malformed> {
        let mut out = match s {
            Selector::Subject if self.subject.is_empty() => Vec::new(),
            Selector::Subject => vec![self.subject()],
            Selector::CommonName => self.attributes(COMMON_NAME),
            Selector::SerialNumber => self.attributes(SERIAL_NUMBER),
            Selector::Email => self.emails.clone(),
            Selector::Dns => self.dns.clone(),
            Selector::Uri => self.uris.clone(),
            Selector::Upn => self.upns.clone(),
            Selector::Kerberos => self.kerberos.clone(),
            Selector::FascN => self
                .fasc_ns
                .iter()
                .map(|f| FascN::decode(f).map(|f| f.to_string()))
                .collect::<Result<_, _>>()?,
            Selector::Edipi => self.edipis()?,
        };
        let mut seen = std::collections::BTreeSet::new();
        out.retain(|v| seen.insert(v.clone()));
        Ok(out)
    }

    /// The DoD ID number, from each place a CAC or a DoD PIV certificate writes it. A
    /// certificate whose places disagree has several values and so names nobody.
    fn edipis(&self) -> Result<Vec<String>, Malformed> {
        let digits = |s: &str| s.len() == 10 && s.bytes().all(|b| b.is_ascii_digit());
        let mut out = Vec::new();
        for u in &self.upns {
            // `1234567890@mil`, or with the six digits of the persona on newer cards
            if let Some(id) = u.strip_suffix("@mil")
                && matches!(id.len(), 10 | 16)
                && id.bytes().all(|b| b.is_ascii_digit())
            {
                out.push(id[..10].to_string());
            }
        }
        for f in &self.fasc_ns {
            let f = FascN::decode(f)?;
            if f.agency == DOD_AGENCY {
                out.push(f.person);
            }
        }
        // `LAST.FIRST.MIDDLE.1234567890`
        for cn in self.attributes(COMMON_NAME) {
            if let Some((_, id)) = cn.rsplit_once('.')
                && digits(id)
            {
                out.push(id.to_string());
            }
        }
        out.extend(
            self.attributes(SERIAL_NUMBER)
                .into_iter()
                .filter(|s| digits(s)),
        );
        Ok(out)
    }

    /// The name of the holder: the value of the first of `order` that the certificate
    /// has. Several values, or one that cannot be a principal's name, are an error and
    /// not a reason to try the next selector, which could name someone else.
    pub fn identity(&self, order: &[Selector]) -> Result<(Selector, String), IdentityError> {
        for &s in order {
            let mut v = self.values(s).map_err(IdentityError::Malformed)?;
            match v.len() {
                0 => continue,
                1 => {
                    let name = v.remove(0);
                    return if usable(&name) {
                        Ok((s, name))
                    } else {
                        Err(IdentityError::Unusable(s))
                    };
                }
                _ => return Err(IdentityError::Ambiguous(s)),
            }
        }
        Err(IdentityError::Missing)
    }

    /// Whether the certificate lists the extended key usage `oid` itself.
    /// `anyExtendedKeyUsage` does not count, since it says nothing about the key.
    pub fn has_extended_key_usage(&self, oid: &str) -> bool {
        self.extended_key_usages.iter().any(|e| e == oid)
    }

    /// Whether the certificate asserts one of `wanted`, and every CA certificate of
    /// `presented` on its path asserts the same policy or `anyPolicy` (RFC 5280 §6.1,
    /// without policy mappings).
    ///
    /// `presented` is what the client sent after its own certificate. A CA between the
    /// certificate and the trust anchor must be among it for the chain to verify, so a
    /// client cannot leave out the one that lacks the policy. It can add another with
    /// the same name, so all of them must pass.
    pub fn asserts_policy(&self, presented: &[Certificate], wanted: &[String]) -> bool {
        wanted.iter().any(|p| {
            if !self.policies.contains(p) {
                return false;
            }
            let mut names = vec![&self.issuer];
            let mut next = 0;
            while next < names.len() {
                let issuer = names[next];
                for ca in presented.iter().filter(|c| c.subject_der == *issuer) {
                    if !ca.policies.iter().any(|x| x == p || x == ANY_POLICY) {
                        return false;
                    }
                    if !names.contains(&&ca.issuer) {
                        names.push(&ca.issuer);
                    }
                }
                next += 1;
            }
            true
        })
    }
}

fn usable(name: &str) -> bool {
    (1..=MAX_NAME).contains(&name.len())
        && name.trim() == name
        && !name.chars().any(char::is_control)
}

/// Why a certificate names nobody.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentityError {
    Malformed(Malformed),
    /// it has none of the configured names
    Missing,
    /// it has more than one of this name
    Ambiguous(Selector),
    /// the name is empty, too long, padded or has control characters
    Unusable(Selector),
}

impl fmt::Display for IdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IdentityError::Malformed(m) => m.fmt(f),
            IdentityError::Missing => f.write_str("it has none of the configured names"),
            IdentityError::Ambiguous(s) => write!(f, "it has more than one {s}"),
            IdentityError::Unusable(s) => write!(f, "its {s} cannot name a principal"),
        }
    }
}

impl std::error::Error for IdentityError {}

/// A name in a certificate that can identify its holder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Selector {
    /// the whole subject in RFC 4514 form
    Subject,
    CommonName,
    /// a subject alternative `rfc822Name`
    Email,
    /// Microsoft's user principal name
    Upn,
    /// `id-pkinit-san`, a Kerberos principal
    Kerberos,
    /// the 32 digits of a PIV card's Federal Agency Smart Credential Number
    FascN,
    /// the ten-digit DoD ID number
    Edipi,
    /// the subject's `serialNumber` attribute, not the certificate's serial number
    SerialNumber,
    Dns,
    Uri,
}

impl Selector {
    pub const ALL: [Selector; 10] = [
        Selector::Subject,
        Selector::CommonName,
        Selector::Email,
        Selector::Upn,
        Selector::Kerberos,
        Selector::FascN,
        Selector::Edipi,
        Selector::SerialNumber,
        Selector::Dns,
        Selector::Uri,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Selector::Subject => "subject",
            Selector::CommonName => "cn",
            Selector::Email => "email",
            Selector::Upn => "upn",
            Selector::Kerberos => "pkinit",
            Selector::FascN => "fasc-n",
            Selector::Edipi => "edipi",
            Selector::SerialNumber => "serial-number",
            Selector::Dns => "dns",
            Selector::Uri => "uri",
        }
    }
}

impl fmt::Display for Selector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Selector {
    type Err = String;

    fn from_str(s: &str) -> Result<Selector, String> {
        Selector::ALL
            .into_iter()
            .find(|x| x.as_str() == s)
            .ok_or_else(|| {
                let known: Vec<&str> = Selector::ALL.iter().map(|s| s.as_str()).collect();
                format!("'{s}' is not one of {}", known.join(", "))
            })
    }
}

/// A Federal Agency Smart Credential Number (SEIWG-012), as PIV cards carry it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FascN {
    pub agency: String,
    pub system: String,
    pub credential: String,
    pub series: String,
    pub issue: String,
    pub person: String,
    pub organization_category: String,
    pub organization: String,
    pub association: String,
}

impl FascN {
    /// Decode the 25 bytes: 40 characters of four data bits, the lowest first, and an
    /// odd parity bit, with separators and a checksum character.
    pub fn decode(b: &[u8]) -> Result<FascN, Malformed> {
        const START: u8 = 0xb;
        const FIELD: u8 = 0xd;
        const END: u8 = 0xf;
        let bad = Malformed("FASC-N");
        if b.len() != 25 {
            return Err(bad);
        }
        let bit = |i: usize| b[i / 8] >> (7 - i % 8) & 1;
        let mut chars = [0u8; 40];
        for (i, c) in chars.iter_mut().enumerate() {
            let bits = [0, 1, 2, 3, 4].map(|j| bit(5 * i + j));
            if bits.iter().sum::<u8>() % 2 != 1 {
                return Err(bad);
            }
            *c = bits[0] | bits[1] << 1 | bits[2] << 2 | bits[3] << 3;
        }
        // the checksum character makes the whole number's data bits cancel out
        if chars.iter().fold(0, |x, c| x ^ c) != 0 {
            return Err(bad);
        }
        let mut at = 0;
        let mark = |want: u8, at: &mut usize| {
            *at += 1;
            if chars[*at - 1] == want {
                Ok(())
            } else {
                Err(bad)
            }
        };
        let digits = |n: usize, at: &mut usize| {
            let part = &chars[*at..*at + n];
            *at += n;
            if part.iter().any(|d| *d > 9) {
                return Err(bad);
            }
            Ok(part
                .iter()
                .map(|d| char::from(b'0' + d))
                .collect::<String>())
        };
        mark(START, &mut at)?;
        let agency = digits(4, &mut at)?;
        mark(FIELD, &mut at)?;
        let system = digits(4, &mut at)?;
        mark(FIELD, &mut at)?;
        let credential = digits(6, &mut at)?;
        mark(FIELD, &mut at)?;
        let series = digits(1, &mut at)?;
        mark(FIELD, &mut at)?;
        let issue = digits(1, &mut at)?;
        mark(FIELD, &mut at)?;
        let person = digits(10, &mut at)?;
        let organization_category = digits(1, &mut at)?;
        let organization = digits(4, &mut at)?;
        let association = digits(1, &mut at)?;
        mark(END, &mut at)?;
        Ok(FascN {
            agency,
            system,
            credential,
            series,
            issue,
            person,
            organization_category,
            organization,
            association,
        })
    }
}

/// The 32 digits in the order of the card, without separators.
impl fmt::Display for FascN {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for part in [
            &self.agency,
            &self.system,
            &self.credential,
            &self.series,
            &self.issue,
            &self.person,
            &self.organization_category,
            &self.organization,
            &self.association,
        ] {
            f.write_str(part)?;
        }
        Ok(())
    }
}

/// The SHA-256 of a certificate's `SubjectPublicKeyInfo` (RFC 7469).
pub fn spki_sha256(cert: &[u8]) -> Option<[u8; 32]> {
    Certificate::parse(cert).ok().map(|c| c.spki_sha256)
}

fn oid(r: &mut Reader<'_>) -> Result<String, Malformed> {
    let bad = r.err();
    der::oid(r.expect(der::OID)?.value).ok_or(bad)
}

fn name(rdns: &[u8]) -> Result<Vec<Vec<Attribute>>, Malformed> {
    let mut r = Reader::new(rdns, "certificate subject");
    let mut out = Vec::new();
    while !r.is_empty() {
        let mut set = r.enter(der::SET)?;
        let mut rdn = Vec::new();
        while !set.is_empty() {
            let mut a = set.enter(der::SEQUENCE)?;
            let oid = oid(&mut a)?;
            let value = a.any()?;
            rdn.push(Attribute {
                oid,
                text: der::text(value),
                raw: value.raw.to_vec(),
            });
        }
        out.push(rdn);
    }
    Ok(out)
}

/// `TYPE=value` with the escapes of RFC 4514. A type without a short name, or a value
/// that is not text, is written as `OID=#hex`.
fn attribute(a: &Attribute) -> String {
    let short = match a.oid.as_str() {
        COMMON_NAME => "CN",
        SERIAL_NUMBER => "serialNumber",
        "2.5.4.6" => "C",
        "2.5.4.7" => "L",
        "2.5.4.8" => "ST",
        "2.5.4.9" => "STREET",
        "2.5.4.10" => "O",
        "2.5.4.11" => "OU",
        "0.9.2342.19200300.100.1.25" => "DC",
        "0.9.2342.19200300.100.1.1" => "UID",
        _ => "",
    };
    match &a.text {
        Some(text) if !short.is_empty() => {
            let mut s = format!("{short}=");
            let last = text.chars().count().saturating_sub(1);
            for (i, c) in text.chars().enumerate() {
                let edge = c == ' ' && (i == 0 || i == last) || c == '#' && i == 0;
                if c == '\0' {
                    s.push_str("\\00");
                    continue;
                }
                if edge || matches!(c, '"' | '+' | ',' | ';' | '<' | '>' | '\\') {
                    s.push('\\');
                }
                s.push(c);
            }
            s
        }
        _ => {
            let hex: String = a.raw.iter().map(|b| format!("{b:02x}")).collect();
            format!("{}=#{hex}", a.oid)
        }
    }
}

/// `KRB5PrincipalName` (RFC 4556) as `component/component@REALM`.
fn kerberos_name(mut r: Reader<'_>) -> Result<String, Malformed> {
    let bad = Malformed("Kerberos principal name");
    let mut seq = r.enter(der::SEQUENCE)?;
    let realm = der::text(seq.enter(explicit(0))?.any()?).ok_or(bad)?;
    let mut name = seq.enter(explicit(1))?.enter(der::SEQUENCE)?;
    name.expect(explicit(0))?; // name type
    let mut parts = name.enter(explicit(1))?.enter(der::SEQUENCE)?;
    let mut components = Vec::new();
    while !parts.is_empty() {
        components.push(der::text(parts.any()?).ok_or(bad)?);
    }
    // a separator inside a part would make two principals read the same
    if components.is_empty()
        || components
            .iter()
            .any(|c| c.is_empty() || c.contains(['/', '@']))
        || realm.is_empty()
        || realm.contains(['/', '@'])
    {
        return Err(bad);
    }
    Ok(format!("{}@{realm}", components.join("/")))
}

/// The named curve of an elliptic-curve key, `None` for a key of another algorithm.
fn curve(spki: &[u8]) -> Result<Option<String>, Malformed> {
    let mut algorithm = Reader::new(spki, "certificate public key").enter(der::SEQUENCE)?;
    if oid(&mut algorithm)? != EC_PUBLIC_KEY {
        return Ok(None);
    }
    oid(&mut algorithm).map(Some)
}

/// The size of an RSA key's modulus in bits, `None` for a key of another algorithm.
fn rsa_bits(spki: &[u8]) -> Result<Option<usize>, Malformed> {
    let mut r = Reader::new(spki, "certificate public key");
    let bad = r.err();
    if oid(&mut r.enter(der::SEQUENCE)?)? != RSA_ENCRYPTION {
        return Ok(None);
    }
    // the first byte of a BIT STRING counts its unused bits
    let key = r.expect(der::BIT_STRING)?.value.get(1..).ok_or(bad)?;
    let modulus = Reader::new(key, "certificate public key")
        .enter(der::SEQUENCE)?
        .expect(der::INTEGER)?
        .value;
    let n = match modulus.iter().position(|b| *b != 0) {
        Some(i) => &modulus[i..],
        None => return Err(bad),
    };
    Ok(Some(8 * n.len() - n[0].leading_zeros() as usize))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;

    fn chain(pem: &str) -> Vec<Certificate> {
        CertificateDer::pem_slice_iter(pem.as_bytes())
            .map(|c| Certificate::parse(&c.unwrap()).unwrap())
            .collect()
    }

    fn cert(pem: &str) -> Certificate {
        chain(pem).remove(0)
    }

    const CARD: &str = include_str!("../testdata/card.pem");
    const PIV_AUTH: &str = "2.16.840.1.101.3.2.1.3.13";
    const MEDIUM_HARDWARE: &str = "2.16.840.1.101.2.1.11.9";

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn every_name_of_a_card() {
        let c = cert(CARD);
        for (s, want) in [
            (
                Selector::Subject,
                "CN=DOE.JANE.Q.1234567890,OU=PKI,OU=DoD,O=U.S. Government,C=US",
            ),
            (Selector::CommonName, "DOE.JANE.Q.1234567890"),
            (Selector::Email, "jane.doe@example.mil"),
            (Selector::Upn, "1234567890@mil"),
            (Selector::Kerberos, "jdoe@EXAMPLE.MIL"),
            (Selector::FascN, "97000001092446011234567890197001"),
            (Selector::Edipi, "1234567890"),
            (
                Selector::Uri,
                "urn:uuid:7b1c5f0e-3f0c-4f0f-9a53-0d6f3a1e2b4c",
            ),
        ] {
            assert_eq!(c.values(s).unwrap(), [want], "{s}");
            assert_eq!(c.identity(&[s]), Ok((s, want.to_string())));
        }
        for s in [Selector::SerialNumber, Selector::Dns] {
            assert_eq!(c.identity(&[s]), Err(IdentityError::Missing), "{s}");
        }
    }

    #[test]
    fn the_first_name_present_is_used() {
        let c = cert(CARD);
        assert_eq!(
            c.identity(&[Selector::Dns, Selector::Upn, Selector::CommonName]),
            Ok((Selector::Upn, "1234567890@mil".into()))
        );
        assert_eq!(c.identity(&[]), Err(IdentityError::Missing));
    }

    #[test]
    fn an_ambiguous_name_does_not_fall_through() {
        let c = cert(include_str!("../testdata/ambiguous.pem"));
        assert_eq!(
            c.identity(&[Selector::Email, Selector::CommonName]),
            Err(IdentityError::Ambiguous(Selector::Email))
        );
    }

    #[test]
    fn places_that_disagree_on_the_edipi_name_nobody() {
        let mut c = cert(CARD);
        c.upns = vec!["1111111111@mil".into()];
        assert_eq!(
            c.identity(&[Selector::Edipi]),
            Err(IdentityError::Ambiguous(Selector::Edipi))
        );
        // the newer form has six digits more
        c.upns = vec!["1234567890117002@mil".into()];
        assert_eq!(c.values(Selector::Edipi).unwrap(), ["1234567890"]);
        // digits before another domain are not a DoD number
        c.upns = vec!["1111111111@example.org".into()];
        assert_eq!(c.values(Selector::Edipi).unwrap(), ["1234567890"]);
    }

    #[test]
    fn unusable_names_are_refused() {
        let mut c = cert(CARD);
        for bad in ["", " jane", "jane ", "ja\nne", &"x".repeat(257)] {
            c.emails = vec![bad.to_string()];
            assert_eq!(
                c.identity(&[Selector::Email, Selector::Upn]),
                Err(IdentityError::Unusable(Selector::Email)),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn usages_and_policies() {
        let c = chain(CARD);
        assert!(c[0].has_extended_key_usage(CLIENT_AUTH));
        assert!(c[0].has_extended_key_usage(SMARTCARD_LOGON));
        assert!(!c[0].has_extended_key_usage(PIV_CARD_AUTH));
        let none = cert(include_str!("../testdata/no-usage.pem"));
        assert!(!none.has_extended_key_usage(CLIENT_AUTH));

        let policy = |p: &str| [p.to_string()];
        assert!(c[0].asserts_policy(&c[1..], &policy(PIV_AUTH)));
        assert!(!c[0].asserts_policy(&c[1..], &policy(MEDIUM_HARDWARE)));
        assert!(c[0].asserts_policy(&c[1..], &[MEDIUM_HARDWARE.into(), PIV_AUTH.into()]));
        assert!(!c[0].asserts_policy(&c[1..], &[]));
        let software = cert(include_str!("../testdata/software.pem"));
        assert!(!software.asserts_policy(&c[1..], &policy(PIV_AUTH)));
    }

    #[test]
    fn a_ca_without_the_policy_does_not_pass_it_on() {
        let c = chain(CARD);
        let mut ca = c[1].clone();
        ca.policies.clear();
        let wanted = [PIV_AUTH.to_string()];
        assert!(!c[0].asserts_policy(std::slice::from_ref(&ca), &wanted));
        // nor beside a good one of the same name
        assert!(!c[0].asserts_policy(&[c[1].clone(), ca.clone()], &wanted));
        ca.policies = vec![ANY_POLICY.into()];
        assert!(c[0].asserts_policy(&[ca], &wanted));
    }

    #[test]
    fn keys() {
        assert_eq!(cert(CARD).rsa_bits, None);
        assert_eq!(cert(CARD).curve.as_deref(), Some("1.2.840.10045.3.1.7"));
        for (pem, bits) in [
            (include_str!("../testdata/rsa2048.pem"), 2048),
            (include_str!("../testdata/rsa3072.pem"), 3072),
        ] {
            assert_eq!(cert(pem).rsa_bits, Some(bits));
            assert_eq!(cert(pem).curve, None);
        }
        let ml_dsa = cert(include_str!("../testdata/ml-dsa-client.pem"));
        assert_eq!((ml_dsa.rsa_bits, ml_dsa.curve), (None, None));
    }

    #[test]
    fn fasc_n() {
        // the example of the PIV technical guidance
        let f = FascN::decode(&hex("d0439458210c2c19a0846d83685a1082108ce73984108ca3fc")).unwrap();
        assert_eq!(f.to_string(), "00320001092446011112223333112232");
        assert_eq!(
            (f.agency.as_str(), f.person.as_str()),
            ("0032", "1112223333")
        );
        for bad in [
            "",
            "d0439458210c2c19a0846d83685a1082108ce73984108ca3",
            // a parity bit, then two characters that keep the parity but not the checksum
            "d0439458210c2c19a0846d83685a1082108ce73984108ca3fd",
            "d0439458210c2c19a0846d83685a1082108ce73984108ca3e0",
        ] {
            assert!(FascN::decode(&hex(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_damaged_certificate_is_an_error_and_not_a_panic() {
        let der = CertificateDer::from_pem_slice(CARD.as_bytes()).unwrap();
        for n in 0..der.len() {
            assert!(Certificate::parse(&der[..n]).is_err());
        }
        for i in 0..der.len() {
            for flip in [0x01, 0x80, 0xff] {
                let mut d = der.to_vec();
                d[i] ^= flip;
                if let Ok(c) = Certificate::parse(&d) {
                    for s in Selector::ALL {
                        let _ = c.identity(&[s]);
                    }
                }
            }
        }
    }

    #[test]
    fn selectors_round_trip() {
        for s in Selector::ALL {
            assert_eq!(s.to_string().parse(), Ok(s));
        }
        assert!("CN".parse::<Selector>().is_err());
        assert_eq!(
            extended_key_usage("smartcard-logon").as_deref(),
            Some(SMARTCARD_LOGON)
        );
        assert_eq!(extended_key_usage("1.2.3").as_deref(), Some("1.2.3"));
        assert_eq!(extended_key_usage("smartcard"), None);
    }
}
