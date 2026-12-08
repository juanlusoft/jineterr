//! Contraseñas (argon2id), tokens aleatorios y hash de sesión.
use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString, rand_core::{OsRng, RngCore}},
};
use sha2::{Digest, Sha256};

pub fn hash_password(pw: &str) -> String {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default().hash_password(pw.as_bytes(), &salt).unwrap().to_string()
}

pub fn verify_password(pw: &str, hash: &str) -> bool {
    PasswordHash::new(hash).map(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok()).unwrap_or(false)
}

/// Token aleatorio de 256 bits en hexadecimal.
pub fn random_token() -> String {
    let mut b = [0u8; 32];
    OsRng.fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn token_hash(t: &str) -> String {
    Sha256::digest(t.as_bytes()).iter().map(|x| format!("{x:02x}")).collect()
}

pub fn valid_username(u: &str) -> bool {
    (1..=64).contains(&u.len()) && u.chars().all(|c| c.is_alphanumeric() || "._-@".contains(c))
}

pub fn valid_password(p: &str) -> bool {
    p.chars().count() >= 6 && p.len() <= 256
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn password_roundtrip() {
        let h = hash_password("contraseña-larga");
        assert!(verify_password("contraseña-larga", &h));
        assert!(!verify_password("otra-cosa-mala", &h));
        assert!(!verify_password("x", "no-es-un-hash"));
    }
    #[test]
    fn tokens() {
        let (a, b) = (random_token(), random_token());
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert_ne!(token_hash(&a), a);
    }
    #[test]
    fn validation() {
        assert!(valid_username("juan.lu") && !valid_username("a b") && !valid_username(""));
        assert!(valid_password("123456") && !valid_password("12345"));
    }
}
