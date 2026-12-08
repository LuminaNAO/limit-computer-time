#!/bin/bash
# Test stand-in for sudo, used through LCT_SUDO by tests/sudo_cli.rs.
#
# It never elevates. "Root" is simulated by making the test policy root
# writable only while the elevated step runs, and read-only again after it.
# Like sudo it prompts on /dev/tty (never stdin), keeps a ticket after a good
# password, allows three tries, and starts the command with a cleared
# environment. It logs its own argv and environment, and the elevated child's
# /proc/<pid>/cmdline and environ, so the tests can check that the parent
# password is in none of them.
#
# Files in $FAKE_SUDO_DIR: sudo-password (the right answer), ticket (cached
# credentials), not-in-sudoers (refuse everyone), calls and prompts (logs).
PATH=/usr/bin:/bin
d="$FAKE_SUDO_DIR"
root="$LCT_POLICY_ROOT"
case "$root" in
    */lct-sudo-test-*) ;;
    *) echo "fake sudo: refusing, LCT_POLICY_ROOT is not a test directory" >&2; exit 8 ;;
esac

{
    printf 'argv:'
    printf ' [%s]' "$@"
    printf '\n'
    printf 'env: %s\n' "$(env | tr '\n' ' ')"
} >> "$d/calls"

prompt='Password: '
nonint=
validate=
while [ $# -gt 0 ]; do
    case "$1" in
        -n) nonint=1; shift ;;
        -v) validate=1; shift ;;
        -p) prompt="$2"; shift 2 ;;
        --) shift; break ;;
        -*) echo "fake sudo: unexpected option $1" >&2; exit 9 ;;
        *) break ;;
    esac
done

user=$(id -un)
ask() {
    if [ -e "$d/not-in-sudoers" ]; then
        echo "$user is not in the sudoers file." > /dev/tty
        return 1
    fi
    for _ in 1 2 3; do
        printf '%s' "${prompt//%p/$user}" > /dev/tty
        echo prompt >> "$d/prompts"
        IFS= read -r -s pw < /dev/tty || return 1
        printf '\n' > /dev/tty
        if [ "$pw" = "$(cat "$d/sudo-password")" ]; then
            touch "$d/ticket"
            return 0
        fi
        echo "Sorry, try again." > /dev/tty
    done
    echo "sudo: 3 incorrect password attempts" > /dev/tty
    return 1
}

if [ -n "$validate" ]; then
    echo validate >> "$d/calls"
    ask
    exit $?
fi
if [ ! -e "$d/ticket" ]; then
    [ -n "$nonint" ] && exit 1
    ask || exit 1
fi
[ $# -eq 0 ] && exit 1
[ "$1" = true ] && exit 0

# The elevated step. Its standard input is held back until its command line
# and environment are logged, so a step that reads a password is caught
# while it runs.
rm -f "$d/captured"
chmod -R u+w "$root"
exec 3<&0
env -i HOME="$HOME" LCT_POLICY_ROOT="$root" SUDO_USER="$user" "$@" \
    < <(until [ -e "$d/captured" ]; do sleep 0.01; done; cat <&3) &
pid=$!
c=
for _ in $(seq 500); do
    c=$(tr '\0' ' ' < "/proc/$pid/cmdline" 2>/dev/null)
    case "$c" in "$1 --elevated"*) break ;; esac
    sleep 0.01
done
printf 'child-cmdline: %s\n' "$c" >> "$d/calls"
printf 'child-environ: %s\n' "$(tr '\0' ' ' < "/proc/$pid/environ" 2>/dev/null)" >> "$d/calls"
touch "$d/captured"
wait "$pid"
rc=$?
chmod -R a-w "$root"
exit "$rc"
