use crate::JwtError;
use jsonwebtoken::crypto::CryptoProvider;

/// The library that computes and verifies signatures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CryptoBackend {
    /// aws-lc-rs, selected by the `aws-lc-rs` feature.
    AwsLcRs,
    /// The RustCrypto crates, selected by the `rust-crypto` feature.
    RustCrypto,
}

/// The backend this build uses, or `None` when no backend feature is enabled.
///
/// Cargo unifies features across a build, so both features may be on at once.
/// `aws-lc-rs` then wins.
pub fn crypto_backend() -> Option<CryptoBackend> {
    if cfg!(feature = "aws-lc-rs") {
        Some(CryptoBackend::AwsLcRs)
    } else if cfg!(feature = "rust-crypto") {
        Some(CryptoBackend::RustCrypto)
    } else {
        None
    }
}

// The provider is named here and never taken from jsonwebtoken's process default.
// That default is undefined when both backend features are enabled, which a
// workspace build does as soon as two crates ask for different backends.
pub(crate) fn provider() -> Result<&'static CryptoProvider, JwtError> {
    #[cfg(feature = "aws-lc-rs")]
    {
        Ok(&jsonwebtoken::crypto::aws_lc::DEFAULT_PROVIDER)
    }
    #[cfg(all(feature = "rust-crypto", not(feature = "aws-lc-rs")))]
    {
        Ok(&jsonwebtoken::crypto::rust_crypto::DEFAULT_PROVIDER)
    }
    #[cfg(not(any(feature = "rust-crypto", feature = "aws-lc-rs")))]
    {
        Err(JwtError::NoCryptoBackend)
    }
}
