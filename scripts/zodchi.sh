#!/bin/sh
# Installed as PREFIX/bin/zodchi; the payload lives in PREFIX/lib/zodchi.
set -eu

self=$0
case $self in
  */*) ;;
  *)
    if [ -f "./$self" ]; then
      self=./$self
    else
      self=$(command -v "$self")
    fi
    ;;
esac
while [ -L "$self" ]; do
  link=$(readlink "$self")
  case $link in
    /*) self=$link ;;
    *) self=${self%/*}/$link ;;
  esac
done
prefix=$(CDPATH= cd -P -- "${self%/*}/.." && pwd -P)
lib=$prefix/lib/zodchi

run_js() {
  script=$1
  shift
  if ! command -v node >/dev/null 2>&1 ||
    ! node -e 'process.exit(Number(process.versions.node.split(".")[0]) >= 24 ? 0 : 1)'; then
    echo 'zodchi: Node.js 24 or newer is required' >&2
    exit 1
  fi
  exec node "$lib/scripts/$script" "$@"
}

case ${1-} in
  onboard | doctor | recommend)
    run_js tools.mjs "$@"
    ;;
  install-tool)
    shift
    run_js tools.mjs install "$@"
    ;;
  marketing)
    run_js marketing.mjs "$@"
    ;;
  project)
    if [ "${2-}" = run ] || [ "${2-}" = staged ] || [ "${2-}" = work ]; then
      : "${Z3_GATEWAY:=$lib/bin/zodchi-gateway}"
      : "${ZODCHI_ROLES:=$lib/roles}"
      export Z3_GATEWAY ZODCHI_ROLES
    fi
    run_js cycle.mjs "$@"
    ;;
  demo)
    shift
    run_js project-demo.mjs "$@"
    ;;
  *)
    exec "$lib/bin/zodchi" "$@"
    ;;
esac
