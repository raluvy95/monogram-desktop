#!/bin/sh
set -eu
umask 077
mkdir -p /tmp/xmpp
cd /tmp/xmpp
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj '/CN=XMPP Test CA' \
    -addext basicConstraints=critical,CA:TRUE -keyout ca.key -out ca.crt
openssl req -new -newkey rsa:2048 -nodes -subj '/CN=localhost' \
    -keyout localhost.key -out localhost.csr
cat > leaf.ext <<'EOF'
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost
EOF
openssl x509 -req -in localhost.csr -CA ca.crt -CAkey ca.key -CAcreateserial \
    -days 2 -extfile leaf.ext -out localhost.crt
rm ca.key
for user in alice bob; do
    prosodyctl register "$user" localhost fixture-password
done
exec /entrypoint.sh
