#!/usr/bin/env bash
# Creates, once, a self-signed code-signing certificate in your login
# keychain: the local one builds sign with, or, with --release, the one
# public releases sign with (docs/native/release.md). The release one must
# stay the same for good: macOS ties permissions to the signature.
#
# Why: an ad-hoc signature is the build's code hash, which every build
# changes, so macOS forgets what you allowed the app (Bluetooth for signing
# in with your phone, camera, microphone) and the keychain's "Always Allow"
# with every build. A certificate of your own keeps one identity from build
# to build. scripts/bundle-macos.sh signs with it whenever it finds it
# (no Apple account needed).
#
# Usage:
#   scripts/signing-cert.sh [--keychain PATH]
#       "Monocode Local Signing" (SOCODE_SIGNING_IDENTITY chooses another),
#       10 years. For this Mac only; not for sharing the app with others.
#   scripts/signing-cert.sh --release --export PATH.p12 [--keychain PATH]
#       "SOCode Release Signing", 20 years, also written to PATH.p12
#       protected by a password you type (or SOCODE_P12_PASSWORD). That file
#       is the only copy of the private key outside this keychain: keep it
#       offline and put it, base64-encoded, with its password into the
#       release CI's secrets. Never make a second release certificate: a new
#       one resets every user's permissions.
#
# Running it again changes nothing. To remove a certificate: Keychain
# Access → login → My Certificates → its name → Delete.
#
# The first build that signs with it may ask whether codesign may use the
# key: choose "Always Allow".
set -euo pipefail
if [ "$(uname -s)" != Darwin ]; then
  echo 'Code-signing certificates are for macOS.' >&2
  exit 1
fi

release=0
export_path=
keychain="$HOME/Library/Keychains/login.keychain-db"
while [ $# -gt 0 ]; do
  case "$1" in
    --keychain) keychain="$2"; shift 2 ;;
    --release) release=1; shift ;;
    --export) export_path="$2"; shift 2 ;;
    *) echo "Unknown option: $1" >&2; exit 1 ;;
  esac
done
if [ "$release" = 1 ]; then
  name="${SOCODE_SIGNING_IDENTITY:-SOCode Release Signing}"
  days=7300
  bits=3072
  if [ -z "$export_path" ]; then
    echo 'A release certificate needs --export PATH.p12: its key must be backed up and go to the release CI.' >&2
    exit 1
  fi
else
  name="${SOCODE_SIGNING_IDENTITY:-Monocode Local Signing}"
  days=3650
  bits=2048
fi
if [ -n "$export_path" ] && [ -e "$export_path" ]; then
  echo "$export_path already exists; choose another path." >&2
  exit 1
fi

if security find-identity -v -p codesigning "$keychain" 2>/dev/null | grep -Fq "\"$name\""; then
  echo "\"$name\" is already in $keychain; builds sign with it."
  if [ -n "$export_path" ]; then
    echo 'To back it up: Keychain Access → My Certificates → right-click it → Export → .p12.' >&2
  fi
  exit 0
fi
if security find-certificate -c "$name" "$keychain" >/dev/null 2>&1; then
  echo "\"$name\" is in $keychain but not trusted for code signing." >&2
  echo "Keychain Access → the certificate → Trust → Code Signing: Always Trust, or delete it and run this again." >&2
  exit 1
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cat > "$work/req.cnf" <<CNF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $name
[ext]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
subjectKeyIdentifier = hash
CNF
# macOS's own openssl (LibreSSL): its PKCS#12 files are the kind `security`
# imports; OpenSSL 3's default ciphers are not.
/usr/bin/openssl req -x509 -newkey "rsa:$bits" -nodes -days "$days" -config "$work/req.cnf" \
  -keyout "$work/key.pem" -out "$work/cert.pem" 2>/dev/null
password="$(/usr/bin/openssl rand -hex 16)"
/usr/bin/openssl pkcs12 -export -inkey "$work/key.pem" -in "$work/cert.pem" \
  -name "$name" -passout "pass:$password" -out "$work/identity.p12"

if [ -n "$export_path" ]; then
  backup_password="${SOCODE_P12_PASSWORD:-}"
  if [ -z "$backup_password" ]; then
    read -rsp "Password for $export_path: " backup_password; echo
    read -rsp 'Again: ' backup_again; echo
    if [ "$backup_password" != "$backup_again" ]; then
      echo 'The passwords differ; nothing was made.' >&2
      exit 1
    fi
  fi
  if [ "${#backup_password}" -lt 12 ]; then
    echo 'Use a password of at least 12 characters; nothing was made.' >&2
    exit 1
  fi
  (umask 077; /usr/bin/openssl pkcs12 -export -inkey "$work/key.pem" -in "$work/cert.pem" \
    -name "$name" -passout "pass:$backup_password" -out "$export_path")
  echo "Wrote $export_path (the certificate and its private key)."
fi

# -T: codesign may use the key.
security import "$work/identity.p12" -k "$keychain" -P "$password" -T /usr/bin/codesign >/dev/null
# codesign takes only identities trusted for code signing. This is your
# account's trust setting for this one certificate; macOS asks for your
# password to change it.
echo "macOS now asks for your password to trust \"$name\" for code signing."
security add-trusted-cert -r trustRoot -p codeSign -k "$keychain" "$work/cert.pem"

if ! security find-identity -v -p codesigning "$keychain" | grep -Fq "\"$name\""; then
  echo "The certificate was imported, but macOS does not trust it for code signing." >&2
  echo "Keychain Access → the certificate → Trust → Code Signing: Always Trust." >&2
  exit 1
fi
echo "Created \"$name\" in $keychain."
if [ "$release" = 1 ]; then
  echo 'scripts/release-macos.sh now signs releases with it.'
  echo "Keep $export_path and its password offline; for CI: base64 -i $export_path | pbcopy."
else
  echo 'Native builds (scripts/dev.sh, scripts/build.sh) now sign with it.'
  echo 'macOS asks once more for Bluetooth, the camera and the microphone, then remembers.'
fi
