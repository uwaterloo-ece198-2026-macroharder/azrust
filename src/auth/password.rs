use argon2::password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash};
use argon2::Argon2;

/// Argon2id PHC hash for storage. Empty passwords are rejected up front.
pub fn hash(password: &str) -> Result<String, String> {
    if password.is_empty() {
        return Err("password required".to_string());
    }
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| e.to_string())
}

/// Verification against the params embedded in the PHC string;
/// unknown/malformed hashes never match.
pub fn verify(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash)
        .is_ok_and(|p| Argon2::default().verify_password(password.as_bytes(), &p).is_ok())
}
