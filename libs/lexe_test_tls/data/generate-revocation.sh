#!/bin/bash
# Generate public verification fixtures. Do not retain private keys.
set -euo pipefail
dest=$(cd "$(dirname "$0")" && pwd)
temp=$(mktemp -d)
trap 'rm -rf "$temp"' EXIT
cd "$temp"
umask 077
cat > ca.cnf <<'CONF'
[ca]
default_ca = test
[test]
database = index
certificate = ca.pem
private_key = ca.key
default_md = sha256
default_crl_days = 365
CONF
touch index
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 730 \
  -keyout ca.key -out ca.pem -subj "/CN=pin.localhost" \
  -addext basicConstraints=critical,CA:TRUE -addext extendedKeyUsage=serverAuth \
  -addext subjectAltName=DNS:pin.localhost
openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
  -keyout leaf.key -out leaf.csr -subj "/CN=rev.localhost"
printf '%s\n' 'subjectAltName=DNS:rev.localhost' 'basicConstraints=CA:FALSE' > ext
openssl x509 -req -in leaf.csr -days 400 -CA ca.pem -CAkey ca.key -set_serial 101 \
  -extfile ext -out leaf.pem
openssl ca -config ca.cnf -gencrl -out clean.crl
openssl ca -config ca.cnf -revoke leaf.pem
openssl ca -config ca.cnf -gencrl -out revoked.crl
printf '01\n' > number
echo crlnumber=number >> ca.cnf
openssl ca -config ca.cnf -gencrl -out v2.crl
for item in ca.pem leaf.pem clean.crl revoked.crl v2.crl; do
  install -m 644 "$item" "$dest/revocation-$item"
done
