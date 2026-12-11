# shellcheck shell=bash
# env.sh -- sourced, never run: environment variables across the renames. Every variable has one name per era,
# DICTATION_X (the neutral name, brand.toml [identity] env_prefix, owner 2026-11-30), VANSPEAK_X and INKWIRE_X, and the
# newest one set wins: the shell half of the core's env.rs and tool/lib/env.ts. Every script that reads one of these
# variables sources this first, so a caller, a test or a plist may set any of the names:
#
#   . "$(dirname "${BASH_SOURCE[0]}")/lib/env.sh"     (or the path to tool/lib from the script)
#
# What it does, once, at source time, over the exported environment only: for each exported name of any era, the
# newest exported name's value is copied into the other two. A copy into a name that was not exported stays a plain
# shell variable, so a child process sees only what its parent exported (and our binaries resolve every name
# themselves): an `env -u INKWIRE_X child` keeps working as before.
# Bash 3.2 and later (compgen -e, printf -v). The older names go at the cleanup release (the rename plan's PR 10).
_dictation_env_alias() {
  local n rest p v exported
  exported=" $(compgen -e | tr '\n' ' ') "
  for n in $(compgen -e); do
    case $n in
      DICTATION_?*) rest=${n#DICTATION_} ;;
      VANSPEAK_?*) rest=${n#VANSPEAK_} ;;
      INKWIRE_?*) rest=${n#INKWIRE_} ;;
      *) continue ;;
    esac
    for p in DICTATION_ VANSPEAK_ INKWIRE_; do
      case $exported in *" $p$rest "*) v=$p$rest; break ;; esac
    done
    for p in DICTATION_ VANSPEAK_ INKWIRE_; do
      [ "$p$rest" = "$v" ] || printf -v "$p$rest" '%s' "${!v}"
    done
  done
}
_dictation_env_alias
unset -f _dictation_env_alias
