#!/bin/sh
# Install or update the voice-note service. Run as root from the repository, after
#   cargo build --release
# Usage: packaging/install.sh [model...]     (default: nano search)
set -eu

[ "$(id -u)" = 0 ] || { echo "Run this as root." >&2; exit 1; }
cd "$(dirname "$0")/.."
binary=${VOICE_NOTE_BINARY:-target/release/voice-note}
[ -x "$binary" ] || { echo "Build it first: cargo build --release" >&2; exit 1; }
"$binary" --version >/dev/null || { echo "$binary does not run on this machine." >&2; exit 1; }

id voice-note >/dev/null 2>&1 ||
    useradd --system --home-dir /var/lib/voice-note --shell /usr/sbin/nologin voice-note

install -d -m 0755 /etc/voice-note
install -d -m 0700 -o voice-note -g voice-note /var/lib/voice-note /var/lib/voice-note/models
[ -e /etc/voice-note/config ] || install -m 0644 packaging/config /etc/voice-note/config

if [ ! -e /etc/voice-note/key.pem ]; then
    # Browsers will warn about this certificate. Replace both files with your own if
    # the site has a certificate authority.
    name=$(hostname)
    addresses=$(hostname -I 2>/dev/null | tr ' ' '\n' | sed -n 's/^\([0-9a-f.:]\{1,\}\)$/,IP:\1/p' | tr -d '\n')
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 825 \
        -subj "/CN=$name" -addext "subjectAltName=DNS:$name,DNS:localhost$addresses" \
        -keyout /etc/voice-note/key.pem -out /etc/voice-note/cert.pem 2>/dev/null
    chown root:voice-note /etc/voice-note/key.pem
    chmod 0640 /etc/voice-note/key.pem
    chmod 0644 /etc/voice-note/cert.pem
    echo "Made a certificate for $name."
fi

# Rename into place, so that a running server is not disturbed
library=$(dirname "$binary")/libzvec_c_api.so
if [ -e "$library" ]; then
    install -m 0755 "$library" /usr/local/lib/libzvec_c_api.so.new
    mv -f /usr/local/lib/libzvec_c_api.so.new /usr/local/lib/libzvec_c_api.so
fi
install -m 0755 "$binary" /usr/local/bin/voice-note.new
mv -f /usr/local/bin/voice-note.new /usr/local/bin/voice-note

[ $# -gt 0 ] || set -- nano search
runuser -u voice-note -- /usr/local/bin/voice-note download "$@" --models /var/lib/voice-note/models

install -m 0644 packaging/voice-note.service /etc/systemd/system/voice-note.service
systemctl daemon-reload
systemctl enable voice-note
systemctl restart voice-note
echo "Running. If nobody can log in yet, open the page and add the first manager. Access code:"
runuser -u voice-note -- /usr/local/bin/voice-note code --data /var/lib/voice-note/statements
