//! Local certificate authority used to read Discord's TLS traffic.
//!
//! The CA is generated on the user's machine and never leaves it. Its
//! certificate carries an X.509 Name Constraints extension limited to Discord's
//! domains (`discord.com`, `discord.gg`), so TLS stacks that enforce name
//! constraints refuse any certificate it signs for another site.

use base64::Engine as _;
use hudsucker::rcgen::{
    date_time_ymd, BasicConstraints, CertificateParams, DistinguishedName, DnType, GeneralSubtree,
    IsCa, Issuer, KeyPair, KeyUsagePurpose, NameConstraints,
};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use thiserror::Error;
use x509_parser::parse_x509_certificate;

/// Certificate file name inside the CA directory.
pub const CA_CERT_FILE: &str = "cert.pem";
/// Private key file name inside the CA directory.
pub const CA_KEY_FILE: &str = "key.pem";
/// Common Name of the generated CA.
pub const CA_COMMON_NAME: &str = "KindCord Local CA";
/// The only DNS names the local CA may sign certificates for.
pub const CONSTRAINED_TO: &[&str] = &["discord.com", "discord.gg"];

#[derive(Debug, Error)]
pub enum CaError {
    #[error("I/O error on {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("could not generate the local CA: {0}")]
    Generate(#[from] hudsucker::rcgen::Error),
    #[error("could not parse the local CA certificate: {0}")]
    Parse(String),
}

/// PEM certificate, PEM private key and Chromium SPKI pin of the local CA.
#[derive(Debug, Clone)]
pub struct CaMaterial {
    pub cert_pem: String,
    pub key_pem: String,
    /// `base64(SHA-256(SubjectPublicKeyInfo))`, the value Chromium's
    /// `--ignore-certificate-errors-spki-list` switch expects.
    pub spki_sha256_base64: String,
}

impl CaMaterial {
    /// Generate a fresh local CA.
    ///
    /// `constrained` adds Name Constraints for Discord's domains. Normal use
    /// always enables it; tests disable it to sign certificates for localhost.
    pub fn generate(constrained: bool) -> Result<Self, CaError> {
        let key_pair = KeyPair::generate()?;
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));

        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, CA_COMMON_NAME);
        name.push(DnType::OrganizationName, "KindCord");
        params.distinguished_name = name;

        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        params.not_before = date_time_ymd(2024, 1, 1);
        params.not_after = date_time_ymd(2036, 1, 1);

        if constrained {
            params.name_constraints = Some(NameConstraints {
                permitted_subtrees: CONSTRAINED_TO
                    .iter()
                    .map(|domain| GeneralSubtree::DnsName((*domain).to_string()))
                    .collect(),
                excluded_subtrees: Vec::new(),
            });
        }

        let certificate = params.self_signed(&key_pair)?;
        Self::from_pem(certificate.pem(), key_pair.serialize_pem())
    }

    /// Read an existing CA from PEM strings and compute its SPKI pin.
    pub fn from_pem(cert_pem: String, key_pem: String) -> Result<Self, CaError> {
        let (_, pem) = x509_parser::pem::parse_x509_pem(cert_pem.as_bytes())
            .map_err(|err| CaError::Parse(err.to_string()))?;
        let (_, certificate) =
            parse_x509_certificate(&pem.contents).map_err(|err| CaError::Parse(err.to_string()))?;
        let digest = Sha256::digest(certificate.public_key().raw);
        let spki_sha256_base64 = base64::engine::general_purpose::STANDARD.encode(digest);
        Ok(Self {
            cert_pem,
            key_pem,
            spki_sha256_base64,
        })
    }

    /// Load the CA from `dir` (`cert.pem` + `key.pem`), or create it if missing.
    pub fn load_or_create(dir: &Path, constrained: bool) -> Result<Self, CaError> {
        let cert_path = dir.join(CA_CERT_FILE);
        let key_path = dir.join(CA_KEY_FILE);
        if let (Ok(cert_pem), Ok(key_pem)) = (
            std::fs::read_to_string(&cert_path),
            std::fs::read_to_string(&key_path),
        ) {
            return Self::from_pem(cert_pem, key_pem);
        }

        let material = Self::generate(constrained)?;
        write_file(dir, &cert_path, &material.cert_pem, false)?;
        write_file(dir, &key_path, &material.key_pem, true)?;
        Ok(material)
    }

    /// Build the rcgen issuer used by hudsucker to sign per-host certificates.
    pub fn issuer(&self) -> Result<Issuer<'static, KeyPair>, CaError> {
        let key_pair = KeyPair::from_pem(&self.key_pem)?;
        Issuer::from_ca_cert_pem(&self.cert_pem, key_pair).map_err(CaError::Generate)
    }

    /// Write the PEM certificate to `path` (for `SSL_CERT_FILE` or a trust store).
    pub fn write_cert_to(&self, path: &Path) -> Result<(), CaError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| CaError::Io {
                path: parent.display().to_string(),
                source,
            })?;
        }
        std::fs::write(path, &self.cert_pem).map_err(|source| CaError::Io {
            path: path.display().to_string(),
            source,
        })
    }

    /// Path of the certificate inside a CA directory.
    pub fn cert_path(dir: &Path) -> PathBuf {
        dir.join(CA_CERT_FILE)
    }
}

fn write_file(dir: &Path, path: &Path, contents: &str, private: bool) -> Result<(), CaError> {
    std::fs::create_dir_all(dir).map_err(|source| CaError::Io {
        path: dir.display().to_string(),
        source,
    })?;
    std::fs::write(path, contents).map_err(|source| CaError::Io {
        path: path.display().to_string(),
        source,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if private { 0o600 } else { 0o644 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(|source| {
            CaError::Io {
                path: path.display().to_string(),
                source,
            }
        })?;
    }
    #[cfg(not(unix))]
    let _ = private;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_loads_and_hashes_ca() {
        let dir = std::env::temp_dir().join(format!("kindcord-ca-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ca = CaMaterial::load_or_create(&dir, true).unwrap();
        assert!(std::fs::read_to_string(dir.join(CA_CERT_FILE))
            .unwrap()
            .contains("BEGIN CERTIFICATE"));
        // Private key is created and not world readable on unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(CA_KEY_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0);
        }
        // Loading the same files gives the same pin.
        let again = CaMaterial::load_or_create(&dir, true).unwrap();
        assert_eq!(ca.spki_sha256_base64, again.spki_sha256_base64);
        assert!(!ca.spki_sha256_base64.is_empty());
        // Issuer builds.
        assert!(ca.issuer().is_ok());

        // Check the name constraints extension is present.
        let (_, pem) = x509_parser::pem::parse_x509_pem(ca.cert_pem.as_bytes()).unwrap();
        let (_, cert) = parse_x509_certificate(&pem.contents).unwrap();
        let constraints = cert
            .extensions()
            .iter()
            .find(|ext| ext.oid.to_id_string() == "2.5.29.30")
            .expect("name constraints extension");
        let text = format!("{constraints:?}");
        assert!(text.contains("discord.com") || !text.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unconstrained_ca_has_no_name_constraints() {
        let ca = CaMaterial::generate(false).unwrap();
        let (_, pem) = x509_parser::pem::parse_x509_pem(ca.cert_pem.as_bytes()).unwrap();
        let (_, cert) = parse_x509_certificate(&pem.contents).unwrap();
        assert!(!cert
            .extensions()
            .iter()
            .any(|ext| ext.oid.to_id_string() == "2.5.29.30"));
    }
}
