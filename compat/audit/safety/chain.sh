#!/bin/sh
# Ephemeral local chain. No certificate stores or external services required.
set -eu
umask 077
cat > config <<'CONFIG'
[req]
distinguished_name = subject
[subject]
[ca]
basicConstraints=critical,CA:TRUE
keyUsage=critical,keyCertSign,cRLSign
[server]
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost
CONFIG
openssl req -config config -new -x509 -newkey rsa:2048 -nodes -sha256 -days 2 \
  -keyout root.key -out root.crt -subj '/CN=Lexe audit root' -extensions ca
for name in intermediate localhost; do
  if [ "$name" = intermediate ]; then parent=root; usage=ca; else parent=intermediate; usage=server; fi
  openssl req -config config -new -newkey rsa:2048 -nodes -keyout "$name.key" -out "$name.csr" -subj "/CN=$name"
  openssl x509 -req -in "$name.csr" -CA "$parent.crt" -CAkey "$parent.key" -CAcreateserial \
    -out "$name.crt" -days 1 -sha256 -extfile config -extensions "$usage"
done
openssl verify -CAfile root.crt -untrusted intermediate.crt localhost.crt
