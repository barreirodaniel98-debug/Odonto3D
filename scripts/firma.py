"""Firma de las actualizaciones de Odonto3D (ed25519).

La app solo instala o aplica lo que venga firmado con la clave privada del autor.
La clave publica va en FIRMA_PUBLICA (src-tauri/src/main.rs); la privada nunca se sube al repo.
Puedes usar la misma clave que en OdontoRX.

Uso:
  python scripts/firma.py generar
  python scripts/firma.py firmar PAPEL ARCHIVO [ARCHIVO ...]
      PAPEL es instalador-macos, instalador-windows o style-override.css.
      Escribe ARCHIVO.sig. Lee la clave de la variable ODONTO3D_FIRMA_PRIVADA.

Requiere: pip install cryptography
"""
import base64, hashlib, os, sys

ETIQUETA = b'Odonto3D-firma-v1\n'
PAPELES = ('instalador-macos', 'instalador-windows', 'style-override.css')


def mensaje(papel, datos):
    return ETIQUETA + papel.lower().encode('ascii') + b'\n' + hashlib.sha256(datos).digest()


def firmar(privada_b64, papel, datos):
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
    priv = Ed25519PrivateKey.from_private_bytes(base64.b64decode(privada_b64.strip()))
    return base64.b64encode(priv.sign(mensaje(papel, datos))).decode('ascii')


def generar():
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
    k = Ed25519PrivateKey.generate()
    raw = serialization.Encoding.Raw
    priv = k.private_bytes(raw, serialization.PrivateFormat.Raw, serialization.NoEncryption())
    pub = k.public_key().public_bytes(raw, serialization.PublicFormat.Raw)
    print('Clave PUBLICA (pegala en FIRMA_PUBLICA de src-tauri/src/main.rs):')
    print('  ' + base64.b64encode(pub).decode())
    print()
    print('Clave PRIVADA (secreto ODONTO3D_FIRMA_PRIVADA en GitHub; no la subas al repo):')
    print('  ' + base64.b64encode(priv).decode())


def main(argv):
    if len(argv) >= 2 and argv[1] == 'generar':
        generar()
        return 0
    if len(argv) >= 4 and argv[1] == 'firmar' and argv[2] in PAPELES:
        privada = os.environ.get('ODONTO3D_FIRMA_PRIVADA', '')
        if not privada:
            print('Falta la variable ODONTO3D_FIRMA_PRIVADA', file=sys.stderr)
            return 1
        for ruta in argv[3:]:
            with open(ruta, 'rb') as f:
                datos = f.read()
            with open(ruta + '.sig', 'w', encoding='ascii') as f:
                f.write(firmar(privada, argv[2], datos) + '\n')
            print('firmado', argv[2], ruta)
        return 0
    print(__doc__)
    return 2


if __name__ == '__main__':
    sys.exit(main(sys.argv))
