//! Verificación de firmas ed25519 de las actualizaciones de Odonto3D.
//!
//! El autor firma cada archivo de la release con su clave privada (scripts/firma.py) y la app
//! solo instala o aplica lo que pase esta verificación con la clave pública que lleva escrita.
//! Se firma el papel del archivo ("instalador-macos", "instalador-windows", "style-override.css")
//! junto con su huella SHA-256, para que la firma de un archivo no sirva para otro.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};

const ETIQUETA: &[u8] = b"Odonto3D-firma-v1\n";

pub fn mensaje(papel: &str, huella_sha256: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(ETIQUETA.len() + papel.len() + 1 + huella_sha256.len());
    m.extend_from_slice(ETIQUETA);
    m.extend_from_slice(papel.to_ascii_lowercase().as_bytes());
    m.push(b'\n');
    m.extend_from_slice(huella_sha256);
    m
}

/// Huella SHA-256 de unos bytes.
pub fn huella(datos: &[u8]) -> [u8; 32] {
    Sha256::digest(datos).into()
}

/// true solo si `firma_b64` es una firma válida de la clave `publica_b64` sobre ese papel y esa huella.
/// Con clave o firma vacía, o con cualquier dato mal formado, devuelve false.
pub fn verificar_huella(publica_b64: &str, papel: &str, huella_sha256: &[u8], firma_b64: &str) -> bool {
    let (Ok(pk), Ok(sig)) = (
        STANDARD.decode(publica_b64.trim()),
        STANDARD.decode(firma_b64.trim()),
    ) else {
        return false;
    };
    let (Ok(pk), Ok(sig)) = (<[u8; 32]>::try_from(pk.as_slice()), <[u8; 64]>::try_from(sig.as_slice())) else {
        return false;
    };
    let Ok(clave) = VerifyingKey::from_bytes(&pk) else {
        return false;
    };
    clave
        .verify_strict(&mensaje(papel, huella_sha256), &Signature::from_bytes(&sig))
        .is_ok()
}

pub fn verificar(publica_b64: &str, papel: &str, datos: &[u8], firma_b64: &str) -> bool {
    verificar_huella(publica_b64, papel, &huella(datos), firma_b64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn claves() -> (SigningKey, String) {
        let sk = SigningKey::generate(&mut rand::rngs::OsRng);
        let pk = STANDARD.encode(sk.verifying_key().to_bytes());
        (sk, pk)
    }

    fn firmar(sk: &SigningKey, papel: &str, datos: &[u8]) -> String {
        STANDARD.encode(sk.sign(&mensaje(papel, &huella(datos))).to_bytes())
    }

    #[test]
    fn firma_valida_pasa() {
        let (sk, pk) = claves();
        let s = firmar(&sk, "instalador-macos", b"dmg");
        assert!(verificar(&pk, "instalador-macos", b"dmg", &s));
    }

    #[test]
    fn archivo_cambiado_no_pasa() {
        let (sk, pk) = claves();
        let s = firmar(&sk, "instalador-macos", b"dmg");
        assert!(!verificar(&pk, "instalador-macos", b"dmg!", &s));
    }

    #[test]
    fn firma_de_otro_papel_no_sirve() {
        let (sk, pk) = claves();
        let s = firmar(&sk, "style-override.css", b"x");
        assert!(!verificar(&pk, "instalador-windows", b"x", &s));
    }

    #[test]
    fn otra_clave_o_datos_vacios_no_pasan() {
        let (sk, _) = claves();
        let (_, otra) = claves();
        let s = firmar(&sk, "style-override.css", b"x");
        assert!(!verificar(&otra, "style-override.css", b"x", &s));
        assert!(!verificar("", "style-override.css", b"x", &s));
        assert!(!verificar(&otra, "style-override.css", b"x", ""));
        assert!(!verificar(&otra, "style-override.css", b"x", "basura"));
    }

    /// La firma que produce scripts/firma.py (Python) la acepta Rust.
    #[test]
    fn compatible_con_el_script_de_python() {
        // Firma generada con scripts/firma.py, clave de prueba fija (semilla de 32 bytes 0x07),
        // papel "style-override.css" y contenido "body{}".
        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let pk = STANDARD.encode(sk.verifying_key().to_bytes());
        let de_python = "bMUoNaOp1YODloc95vg1XIUFlBg80UgCz/XLT02gSPSgVRWMwRURzIU55790MyHxzxiTkQXsPHqb/8Rccpb0Cg==";
        assert!(verificar(&pk, "style-override.css", b"body{}", de_python));
        assert!(!verificar(&pk, "style-override.css", b"body{ }", de_python));
    }
}
