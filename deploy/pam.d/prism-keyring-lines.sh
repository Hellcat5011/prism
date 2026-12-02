#!/bin/sh
# Run as root (pkexec, from prism_common::keyring::set_login_pam, by path when root's copy
# matches, else inline; stage B runs it in its container). Removes the line pairs Prism marked in greetd's and passwd's PAM services,
# then adds the wanted ones.
# $1 = off | gnome | prism (greetd), $2 = off | prism (passwd), $3 = how the lines name
# pam_prism_keyring (one of two fixed values).
m='# prism: keyring'
case "$3" in
    pam_prism_keyring.so|/usr/local/lib/security/pam_prism_keyring.so) ;;
    *) exit 2 ;;
esac
for f in /etc/pam.d/greetd /etc/pam.d/passwd; do
    if [ -f "$f" ] && grep -qx "$m" "$f"; then
        sed -i -e '/^# prism: keyring$/,+1d' "$f" || exit 1
    fi
done
# A file that does not end with a newline gets one first (appended lines would join its last).
nl() { if [ -s "$1" ] && [ -n "$(tail -c 1 "$1")" ]; then echo >> "$1" || exit 1; fi; }
g=/etc/pam.d/greetd
if [ -f "$g" ]; then
    [ "$1" = off ] || nl "$g"
    case "$1" in
        gnome) printf '%s\n' "$m" 'auth       optional     pam_gnome_keyring.so' "$m" 'session    optional     pam_gnome_keyring.so auto_start' >> "$g" || exit 1 ;;
        prism) printf '%s\n' "$m" "auth       optional     $3" "$m" "session    optional     $3" >> "$g" || exit 1 ;;
    esac
fi
if [ "$2" = prism ] && [ -f /etc/pam.d/passwd ]; then
    nl /etc/pam.d/passwd
    printf '%s\n' "$m" "password   optional     $3" >> /etc/pam.d/passwd || exit 1
fi
exit 0
