# The latest stable Prosody, from Prosody's own Debian repository.
# The official prosody/prosody image on Docker Hub stopped at 0.11.9 in 2021, so it is not used.
# Pinned by digest, so a rebuild never silently picks up a different base. Dependabot (docker ecosystem) proposes
# the new digest as a pull request when Debian publishes one.
FROM debian:stable-slim@sha256:a717a33469731894e77e912ea7d714e27c2dc38ee6554fd1a3102e92999cfc66

# The signing key is downloaded over HTTPS, then checked against the fingerprints below before apt may trust it. The
# build stops when the file holds any other key, or lacks one of these (the old 1024-bit DSA key and the 2025 RSA key).
# apt trusts every key in a signed-by file, so the whole set is compared, not just one fingerprint. To update: download
# the key, run `gpg --show-keys --with-colons --with-fingerprint` on it, and replace the two lines of primary keys.
ARG PROSODY_KEY_FINGERPRINTS="107D65A0A148C237FDF00AB47393D7E674D9DBB5 AD3B912769C5F962DCBA7956F7A37EB33D0B25D7"

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl gnupg \
 && curl -fsSL https://prosody.im/files/prosody-debian-packages.key -o /usr/share/keyrings/prosody-debian-packages.gpg \
 && gpg --show-keys --with-colons --with-fingerprint /usr/share/keyrings/prosody-debian-packages.gpg \
      | awk -F: '$1 == "pub" {primary = 1; next} primary && $1 == "fpr" {print $10; primary = 0}' | sort > /tmp/found \
 && printf '%s\n' ${PROSODY_KEY_FINGERPRINTS} | sort > /tmp/expected \
 && diff /tmp/expected /tmp/found \
 && rm -rf /root/.gnupg /tmp/found /tmp/expected \
 && . /etc/os-release \
 && echo "deb [signed-by=/usr/share/keyrings/prosody-debian-packages.gpg] https://packages.prosody.im/debian ${VERSION_CODENAME} main" \
      > /etc/apt/sources.list.d/prosody.list \
 && apt-get update \
 && apt-get install -y --no-install-recommends prosody lua-unbound \
 && apt-get purge -y curl gnupg && apt-get autoremove -y \
 && rm -rf /var/lib/apt/lists/*

COPY entrypoint.sh /entrypoint.sh
RUN chmod +x /entrypoint.sh

USER prosody
EXPOSE 5222 5280
# Runs Prosody in the foreground (the config sets daemonize = false) and stops the container after an idle hour.
ENTRYPOINT ["/entrypoint.sh"]
