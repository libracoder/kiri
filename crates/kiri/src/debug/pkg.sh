#!/bin/bash
# pkg: more tools in a `kiri debug` session. mise first, Alpine's packages for
# what mise can't run on musl. What mise must never read (the target's
# mise.toml, .tool-versions and the like) is settled by the image's environment
# and /etc/kiri/mise.toml (toolbox.rs).
tools=/kiri-tools
# Alpine's packages are installed in the session's own container, and so is its
# record of them. With a volume, `state` there keeps one of the package too, and
# `kept`, last on PATH, a stub per program: a later session brings the package
# back from the volume's cache the first time one is run.
ours=/var/lib/kiri-pkg
# "command package" lines from Alpine's index, made with the toolbox.
table=/etc/kiri/commands
usage='pkg install NAME[@VERSION]...   mise'\''s tools, else Alpine'\''s packages (psql, redis-cli, nvim...)
                                kept for later sessions
pkg remove NAME...              and no longer kept
pkg list
pkg help'
# Where a package puts its programs, and the toolbox's own programs and packages.
bindirs='/usr/local/sbin /usr/local/bin /usr/sbin /usr/bin /sbin /bin'
own=/etc/kiri/zsh/own
base=/etc/kiri/packages
apkconf=/etc/apk/config
pkg=/usr/local/bin/pkg
# No stub in what runs here, apk's triggers included: it would wait for the lock.
PATH=${PATH//:$tools\/kept/}

# mise's tools that have nothing to run on this machine, "TOOL why", made with
# the toolbox.
unready=/etc/kiri/mise-unready

# At a terminal, marks and colours, and one line while something installs, its
# output kept for a failure. Anywhere else, plain lines and all of it.
tty='' good=pkg: bad=pkg: note=pkg: dim='' off=''
if [ -t 2 ] && [ "${TERM-}" != dumb ]; then
  tty=1 good=✓ bad=✗ note=·
  [ -n "${NO_COLOR-}" ] || good=$'\e[32m✓\e[0m' bad=$'\e[31m✗\e[0m' note=$'\e[38;5;244m·\e[0m' dim=$'\e[38;5;244m' off=$'\e[0m'
fi
say() { echo "$note $*" >&2; }
fail() { echo "$bad $*" >&2; }

# quiet WHAT CMD...: at a terminal a line says WHAT meanwhile, and what CMD
# prints is kept for `shown`. A job of a script ignores Ctrl-C: it is ended here.
log='' hush='' offed='' new=''
# (`hush`: said nowhere unless it fails, at a terminal or not.)
trap '[ -z "$log" ] || rm -f "$log"; [ -z "$new" ] || rm -rf "$new"; [ -z "$offed" ] || online' EXIT
quiet() {
  local what=$1 code i=0 marks='⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏'
  shift
  [ -n "$tty$hush" ] && { [ -n "$log" ] || log=$(mktemp); } || { "$@" >&2; return; }
  "$@" >"$log" 2>&1 &
  trap 'kill $! 2>/dev/null; [ -z "$tty" ] || printf "\r\e[K" >&2; exit 130' INT TERM HUP
  while kill -0 $! 2>/dev/null; do
    [ -z "$tty" ] || printf '\r\e[K%s %s%s%s' "${marks:i++%10:1}" "$dim" "$what" "$off" >&2
    sleep 0.1
  done
  wait $!
  code=$?
  trap - INT TERM HUP
  [ -z "$tty" ] || printf '\r\e[K' >&2
  return $code
}
# The end of what the last one said, after it failed.
shown() {
  [ -z "$log" ] || tr '\r' '\n' <"$log" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g' | tr -d '\000-\010\013-\037' | grep -v '^[[:space:]]*$' |
    tail -n 15 | sed "s/^/  $dim/; s/\$/$off/" >&2
}

# Nothing here, mise and apk included, looks at the folder pkg is run from.
cd / || exit 1
case ${1-} in
  help | -h | --help) echo "$usage"; exit ;;
esac

# One install or removal at a time, across the sessions that share the volume.
# What runs meanwhile doesn't get the lock (`9>&-`): a process it leaves behind,
# as busybox's timeout does, would keep it.
locked() {
  exec 9>$tools/lock
  flock -n 9 || { say "waiting for another session's install"; flock 9; }
  online
  # A fetch that was killed.
  rm -rf $tools/new
}
# apk with no network, and what it runs of its own told so too, in its
# configuration: postgresql's trigger would wait 11 s for a name server. (A
# `del` is given the cache too, for the indexes it would else warn of.)
offline() {
  local code
  [ -e $apkconf ] || { offed=1; echo no-network >$apkconf; }
  "$@" 9>&-
  code=$?
  online
  return $code
}
# What a killed one left of apk's configuration.
online() { [ "$(cat $apkconf 2>/dev/null)" != no-network ] || rm -f $apkconf; }

# A name server answers for Alpine's mirror, or a proxy does the asking.
resolves() { [ -n "${http_proxy-}${https_proxy-}" ] || timeout 5 getent hosts dl-cdn.alpinelinux.org >/dev/null 2>&1; }

# A name as typed: what mise calls it (nothing: Alpine only), Alpine's package,
# and the command that shows it runs.
names() {
  mise=$1 apk=$1 cmd=$1 several=
  case $1 in
    rg | ripgrep) mise=ripgrep apk=ripgrep cmd=rg ;;
    python | python3 | pip) mise=python apk=python3 cmd=python3 ;;
    node | nodejs | npm) mise=node apk=nodejs cmd=node ;;
    go | golang) mise=go ;;
    btm | bottom) mise=bottom apk=bottom cmd=btm ;;
    nvim | neovim) mise='' apk=neovim cmd=nvim ;;
    psql | postgresql) mise='' apk=postgresql18-client cmd=psql ;;
    java) mise='' apk=openjdk21 cmd=java ;;
    redis | redis-cli) mise='' apk=redis cmd=redis-cli ;;
    sqlite | sqlite3) mise='' apk=sqlite cmd=sqlite3 ;;
    mysql | mariadb) mise='' apk=mariadb-client cmd=mariadb ;;
    aws | awscli | aws-cli) mise='' apk=aws-cli cmd=aws ;;
    *) provides "$1" ;;
  esac
  state=$tools/state/${cmd//\//_}
  mine=$ours/${cmd//\//_}
}

# One record a package: where this name has none, the one another name made.
reuse() {
  local record source package
  [ ! -f "$state" ] && [ ! -f "$mine" ] || return 0
  for record in $tools/state/* $ours/*; do
    { read -r source package _ <"$record"; } 2>/dev/null && [ "$source" = apk ] && [ "$package" = "$apk" ] || continue
    state=$tools/state/${record##*/} mine=$ours/${record##*/}
    return 0
  done
}

# Alpine's package for a command that nothing of mise's and no package is named
# after (dig: bind-tools): one sets $apk, more are listed in $several.
provides() {
  local found
  [ -r $table ] || return 0
  ! in_registry "$1" || unfit >/dev/null || return 0
  found=$(awk -v c="$1" '$1 == c { print $2 }' $table)
  case $'\n'$found$'\n' in
    $'\n\n' | *$'\n'"$1"$'\n'*) ;;
    *$'\n'*$'\n'*$'\n') several=$(echo $found) ;;
    *) apk=$found ;;
  esac
}

# Whether mise's download for a backend ("core:node", "aqua:x/y") is ready to
# run here. Of mise's own tools only these are: others are compiled (ruby,
# erlang), installed by an installer (rust) or need glibc (java, deno). Nor is
# tokei, which aqua would build, or yarn, which needs a node.
ready() {
  case $1 in
    core:node* | core:python* | core:go | core:go@* | core:bun* | core:zig*) ;;
    core:* | aqua:XAMPPRocky/tokei* | aqua:yarnpkg/*) return 1 ;;
  esac
}

# Whether mise has a tool of that name that is ready to run: its registry
# without plugins, which mise's configuration turns off.
in_registry() {
  local found
  found=$(mise registry -- "$1" 2>/dev/null)
  [ -n "$found" ] && ready "${found%% *}"
}

# Whether it starts at all: one built for another libc or machine doesn't.
runs() {
  timeout 20 "$1" --version </dev/null >/dev/null 2>&1
  case $? in 126 | 127 | 132 | 134 | 135 | 136 | 139) return 1 ;; esac
}

# A program of mise's, on PATH. A script in place of a link: npm and others find
# their files from the path they are run by. Never written through a link.
expose() {
  local at=$tools/bin/${1##*/}
  rm -f "$at" && printf '#!/bin/sh\nexec "%s" "$@"\n' "$1" >"$at" && chmod 755 "$at"
}

# A name that can be a file's: a program's, or a record's.
plain() { [[ $1 =~ ^[A-Za-z0-9_][A-Za-z0-9._+-]{0,63}$ ]]; }
# FILE [MODE]: from standard input, whole or not at all.
publish() {
  local new=${1%/*}/.new.$$
  cat >"$new" && chmod "${2:-644}" "$new" && mv -f "$new" "$1" || { rm -f "$new"; return 1; }
}

# The record of a name, this session's or the volume's: "mise TOOL VERSION" or
# "apk PACKAGE VERSION", then its programs, and for Alpine's one "needs
# PACKAGE..." line, what it takes beyond the toolbox.
forget() {
  [ -f "$state" ] || return 0
  if grep -q '^mise ' "$state"; then
    { read -r _; while read -r program; do rm -f "$tools/bin/$program"; done; } <"$state"
    rm -f "$state"
  else
    drop
  fi
}

# A program of a kept package, $1 of record $2: the system's where it is, else
# brought back by a child, so that the program keeps the folder, input and
# environment it was run with, and nothing of ours is in its output.
stub() {
  publish "$tools/kept/$1" 755 <<EOF
#!/bin/sh
# kept $2
run() { for _kiri_d in $bindirs; do [ ! -x "\$_kiri_d/$1" ] || exec "\$_kiri_d/$1" "\$@"; done; }
run "\$@"
$pkg bring $2 </dev/null >&2 || exit
run "\$@"
echo 'pkg: what $2 keeps has no $1' >&2
exit 127
EOF
}
# The programs a record names.
programs_of() { sed -n '1d; /^needs /q; p' "$1"; }
# The stubs of record $1.
restub() {
  local program programs key=${1##*/}
  programs=$(programs_of "$1")
  for program in $programs; do
    [ -e "$tools/bin/$program" ] || stub "$program" "$key" || return 1
  done
}
# The stubs of record $1, but for the programs named after it.
unstub() {
  local key=$1 file line
  shift
  for file in $tools/kept/*; do
    { read -r line; read -r line; } 2>/dev/null <"$file" && [ "$line" = "# kept $key" ] && [[ " $* " != *" ${file##*/} "* ]] && rm -f "$file"
  done
  return 0
}

# Every package of an Alpine record.
packages_of() {
  local package word rest
  { read -r _ package _; echo "$package"; while read -r word rest; do [ "$word" != needs ] || printf '%s\n' $rest; done; } <"$1"
}
# The cache's files of the packages named that no kept record needs; with no
# record left, all of them.
purge() {
  local record file name needed=' ' any=''
  for record in $tools/state/*; do
    grep -q '^apk ' "$record" 2>/dev/null || continue
    any=1
    needed+="$(packages_of "$record" | tr '\n' ' ')"
  done
  [ -n "$any" ] || { rm -f $tools/apk/*.apk; return; }
  for file in $tools/apk/*.apk; do
    name=${file##*/} name=${name%-*-r*}
    [[ $needed == *" $name "* || " $* " != *" $name "* ]] || rm -f "$file"
  done
}
# After a download: the older copies of what it replaced.
prune() {
  local file copy have packages
  mapfile -t packages < <(packages_of "$state")
  have=" $(apk list --installed "${packages[@]}" 2>/dev/null | cut -d' ' -f1 | tr '\n' ' ')"
  for file in $tools/apk/*.apk; do
    copy=${file##*/} copy=${copy%.*.apk}
    [[ $have != *" ${copy%-*-r*}-"[0-9]* || $have == *" $copy "* ]] || rm -f "$file"
  done
}
# The volume's record of Alpine's $state: its stubs, itself and its downloads.
drop() {
  local packages record
  packages=$(packages_of "$state")
  unstub "${state##*/}"
  rm -f "$state"
  purge $packages
  # Some may be another kept package's too (mosh brings openssh's): its again.
  for record in $tools/state/*; do
    ! grep -q '^apk ' "$record" 2>/dev/null || restub "$record"
  done
  return 0
}

# What stands in the system's folders of programs.
listed() {
  local folder file
  for folder in $bindirs; do
    for file in "$folder"/*; do [ ! -x "$file" ] || echo "${file##*/}"; done
  done | sort -u
}
# What $apk takes beyond the toolbox, itself included.
needed() { apk query --installed --recursive --fields name "$apk" 2>/dev/null | sed -n 's/^Name: //p' | grep -vxF -f $base; }
# The programs of $apk, $1 being what was listed before: those that appeared,
# those that are or lead to a file of it or of what it needs (a trigger links
# psql and java, and did already if an install was interrupted), $cmd, and those
# its record had; those that are there, and none the toolbox has of its own,
# which come first on PATH.
brought() {
  local after files program packages
  after=$(listed)
  mapfile -t packages < <(needed)
  # (Without --no-network, apk would look for the indexes first: 10 s offline.)
  {
    comm -13 <(echo "$1") <(echo "$after")
    files=$(apk info --no-network -L "${packages[@]}" 2>/dev/null)
    sed -nE 's,^(usr/)?(local/)?s?bin/([^/]+)$,\3,p' <<<"$files"
    for program in $(grep -vxF -f $own <<<"$after"); do
      ! grep -qxF -- "$(readlink -f "$(type -P -- "$program")" | cut -c2-)" <<<"$files" || echo "$program"
    done
    echo "$cmd"
    ! grep -q "^apk $apk " "$state" 2>/dev/null || programs_of "$state"
  } | grep -xF -f <(echo "$after") | grep -vxF -f $own | sort -u
}

# Why mise can't give its $mise on this machine, if the table says so.
unfit() {
  awk -v tool="$mise" '$1 == tool { sub(/^[^ ]+ /, ""); print; found = 1; exit } END { exit !found }' $unready 2>/dev/null
}

# A download of $mise did not run here, with this mise: noted in the volume, and
# not offered again. Typed by hand, `pkg install` tries once more.
mise_and_tool() { echo "$(mise --version 2>/dev/null | cut -d' ' -f1) $mise"; }
spent() { [ -f $tools/did-not-run ] && grep -q -F -x -e "$(mise_and_tool)" $tools/did-not-run; }

known_to_mise() {
  [ -n "$mise" ] || return 1
  [[ $mise == *:* ]] || { in_registry "$mise" && ! unfit >/dev/null; } || return 1
  [ -z "${KIRI_PKG_OFFERED-}" ] || ! spent
}

# Why mise's was not had. Not at a terminal it is said at once; at one, only if
# Alpine can't give the tool either.
gave_up() {
  why=$1
  [ -n "$tty" ] || say "$1"
}

by_mise() {
  local version=$1 where dir file bins=() main=()
  quiet "installing $mise from mise" mise install "$mise@$version" || return 1
  where=$(mise where "$mise@$version") || return 1
  while read -r dir; do
    for file in "$dir"/*; do [ -f "$file" ] && [ -x "$file" ] && bins+=("$file"); done
  done < <(mise bin-paths "$mise@$version")
  for file in "${bins[@]}"; do [ "${file##*/}" = "$cmd" ] && main+=("$file"); done
  # None carries the name: every one of them has to run.
  [ ${#main[@]} -gt 0 ] || main=("${bins[@]}")
  [ ${#main[@]} -gt 0 ] || { gave_up "$mise installed no program"; quiet "removing $mise" mise uninstall "$mise@${where##*/}"; return 1; }
  for file in "${main[@]}"; do
    runs "$file" && continue
    gave_up "mise's $mise ${where##*/} does not run here"
    spent || mise_and_tool >>$tools/did-not-run
    # Quietly: what is worth telling is that it doesn't run.
    mise uninstall "$mise@${where##*/}" >/dev/null 2>&1 9>&-
    return 1
  done
  forget
  {
    echo "mise $mise ${where##*/}"
    for file in "${bins[@]}"; do expose "$file" && echo "${file##*/}"; done
  } | publish "$state"
  # A privileged target's session has no volume to keep it in.
  mountpoint -q $tools && file= || file=", for this session only"
  if [ -n "$tty" ]; then
    echo "$good $mise ${where##*/} ${dim}from mise${file:-, kept for later sessions}$off" >&2
  else
    say "$mise ${where##*/} installed from mise$file"
  fi
  # The toolbox's own programs come first on PATH.
  for file in "${main[@]}"; do
    where=$(command -v "${file##*/}") && [ "$where" != "$tools/bin/${file##*/}" ] &&
      say "${file##*/} is still $where: run $tools/bin/${file##*/} for the one just installed"
  done
  return 0
}

by_apk() {
  local version file had='' before kept
  reuse
  apk info -e "$apk" >/dev/null && had=1
  before=$(listed)
  # apk takes a cached file by its name and size: what is kept is fetched again
  # where the install fails.
  if ! quiet "installing $apk from Alpine's packages" apk add --update-cache --cache-dir $tools/apk "$apk" &&
    ! { grep -q '^apk ' "$state" 2>/dev/null && resolves && fetch "installing $apk again"; }; then
    # apk still wants one it could not download, and every later install would fail on it.
    [ -n "$had" ] || offline apk del --no-network "$apk" >/dev/null 2>&1
    return 1
  fi
  version=$(apk list --installed "$apk" 2>/dev/null | head -n 1 | cut -d' ' -f1)
  file=$(command -v "$cmd") || file=$(apk info -L "$apk" 2>/dev/null | grep -m 1 -E '^(usr/)?s?bin/' | sed 's|^|/|')
  if [ -n "$file" ] && ! runs "$file"; then
    log=
    fail "Alpine's $apk does not run here"
    offline quiet "removing $apk" apk del --no-network --cache-dir $tools/apk "$apk"
    return 1
  fi
  keep_apk "$(brought "$before")" && kept='kept for later sessions' || kept='for this session only'
  if [ -n "$tty" ]; then
    echo "$good ${version:-$apk} ${dim}from Alpine's packages, $kept$off" >&2
  else
    say "${version:-$apk} installed from Alpine's packages, $kept"
  fi
}

# This session's record of $apk, and with a volume the one later sessions bring
# it back by, with a stub for each of its programs, named here: never over a
# record or a program of mise's. 1: it is this session's only, which it is too
# with no program to stand for.
keep_apk() {
  local version program programs=() needs key=${state##*/}
  version=$(apk list --installed "$apk" 2>/dev/null | head -n 1 | cut -d' ' -f1)
  version=${version#"$apk"-}
  mkdir -p $ours && echo "apk $apk $version" >"$mine"
  mountpoint -q $tools && plain "$key" && ! grep -q '^mise ' "$state" 2>/dev/null || return 1
  for program in $1; do plain "$program" && [ ! -e "$tools/bin/$program" ] && programs+=("$program"); done
  [ ${#programs[@]} -gt 0 ] || { ! grep -q '^apk ' "$state" 2>/dev/null || { unstub "$key"; rm -f "$state"; }; return 1; }
  needs=$(needed)
  mkdir -p $tools/kept && printf '%s\n' "apk $apk $version" "${programs[@]}" "needs $(echo $needs)" | publish "$state" || return 1
  restub "$state" || return 1
  unstub "$key" "${programs[@]}"
}

# $apk from the volume's cache, with no network: 1, and apk's world as it was,
# where it can't.
cached() {
  local had='' code
  apk info -e "$apk" >/dev/null && had=1
  offline quiet "bringing back $apk" apk add --no-network --cache-dir $tools/apk "$apk"
  code=$?
  [ $code = 0 ] || [ -n "$had" ] || offline apk del --no-network "$apk" >/dev/null 2>&1
  return $code
}

# $apk from the network into a folder of its own, $1 said meanwhile: no copy in
# the cache is trusted, and it loses nothing unless apk is done.
fetch() {
  local code
  new=$tools/new
  rm -rf $new && mkdir $new || return 1
  quiet "$1" apk add --update-cache --cache-dir $new "$apk" 9>&-
  code=$?
  [ $code != 0 ] || mv -f $new/* $tools/apk/
  rm -rf $new
  return $code
}

# For a stub: the package of record $1, back in this session.
bring() {
  local key=$1 source before had='' version
  plain "$key" || return 127
  state=$tools/state/$key mine=$ours/$key cmd=$key hush=1
  exec 9>$tools/lock
  flock -n 9 || quiet "waiting for another install" flock 9
  online
  rm -rf $tools/new
  { read -r source apk _ <"$state"; } 2>/dev/null && [ "$source" = apk ] || {
    fail "$key was removed: pkg install $key keeps it again"
    return 127
  }
  # Another brought it back while this one waited.
  [ ! -f "$mine" ] || ! apk info -e "$apk" >/dev/null || return 0
  before=$(listed)
  if ! cached; then
    # (Asked first: apk would take 20 s to find there is no network.)
    if ! quiet "fetching $apk again" resolves 9>&-; then
      fail "$key is kept, but its files are missing or too old, and this target has no network"
      say "from outside: kiri debug --tools $key ${KIRI_DEBUG_TARGET:-TARGET}"
      return 127
    fi
    apk info -e "$apk" >/dev/null && had=1
    if ! fetch "fetching $apk again"; then
      [ -n "$had" ] || offline apk del --no-network "$apk" >/dev/null 2>&1
      shown
      fail "$key is kept, but Alpine's $apk could not be installed"
      say "to stop keeping it: pkg remove $key"
      return 127
    fi
    keep_apk "$(brought "$before")"
    prune
    version=$(apk list --installed "$apk" 2>/dev/null | head -n 1 | cut -d' ' -f1)
    [ -z "$tty" ] || say "$apk ${version#"$apk"-} fetched again: the kept copy did not fit this toolbox"
    return 0
  fi
  keep_apk "$(brought "$before")"
  return 0
}

# NAME[@VERSION].
split() {
  name=$1 version=
  [[ $1 != ?*@* ]] || name=${1%@*} version=${1##*@}
}

install_one() {
  local name version why='' said=''
  split "$1"
  case $name in
    -*) fail "$name is no tool's name"; return 1 ;;
  esac
  case $name in
    core:* | aqua:* | github:* | gitlab:* | ubi:* | http:*) ready "$name" ;;
    *:*) false ;;
  esac || {
    fail "$name: mise would build it, run another installer or lack what it needs: pkg takes what comes ready to run (core:node, python, go, bun, zig; aqua:, github:, gitlab:, ubi:, http:), or a name on its own (pkg install ${name##*[:/]})"
    return 1
  }
  names "$name"
  [ -z "$several" ] || { fail "several of Alpine's packages have $name, pkg install one of: $several"; return 1; }
  if known_to_mise; then
    by_mise "${version:-latest}" && return
    if [ -n "$version" ]; then
      # What it says for itself, else what mise printed.
      [ -n "$why" ] || { shown; why="mise can't give $name@$version here"; }
      fail "$why: nothing else was installed"
      return 1
    fi
    # What mise printed is told only if Alpine can't give it either.
    [ -n "$why" ] || { why="mise could not install it" said=$(shown 2>&1); }
    [ -n "$tty" ] || say "trying Alpine's package"
  else
    ! why=$(unfit) || [ -n "$tty" ] || say "$why"
    if [ -n "$version" ]; then
      fail "$name@$version: ${why:-mise has no $name here}, and Alpine's packages have one version each (pkg install $name)"
      return 1
    fi
  fi
  ! grep -qxF -e "$apk" $base 2>/dev/null || { say "$name is in the toolbox already"; return 0; }
  by_apk && return
  if [ -z "$tty" ]; then
    say "neither mise nor Alpine could give $name"
    return 1
  fi
  [ -z "$said" ] || echo "$said" >&2
  # No package has the name: one line says so, not apk's four. Without the
  # index, which apk could not fetch, it doesn't know.
  if grep -q '^WARNING: updating ' "$log" 2>/dev/null; then
    fail "$name: ${why:+$why, and }Alpine's packages could not be fetched: is there a network?"
  elif grep -q -F "$apk (no such package)" "$log" 2>/dev/null; then
    fail "$name: ${why:+$why, and }Alpine has no package of that name"
  else
    shown
    fail "$name: ${why:+$why, and }Alpine's package could not be installed"
  fi
  return 1
}

# For the session's offer (zshrc): what `pkg install` would take for a command,
# with neither the network nor a write: "mise TOOL", "apk PACKAGE", "several
# PACKAGE...", "no WHY" for a tool of mise's that this machine can't have, or
# nothing.
if [ "${1-}" = which ]; then
  LC_ALL=C
  [[ $# -eq 2 && $2 =~ ^[A-Za-z0-9_][A-Za-z0-9._+-]{0,63}$ ]] || exit 1
  # A package's name that `install` takes, and no command's.
  case $2 in ripgrep | nodejs | golang | bottom | neovim | postgresql | sqlite | awscli | aws-cli) exit 1 ;; esac
  KIRI_PKG_OFFERED=1
  names "$2"
  if [ -n "$several" ]; then echo "several $several"
  elif known_to_mise; then echo "mise $mise"
  # (Alpine's table has `java` under java-common, which is only the launcher.)
  elif [ "$2" = java ] || grep -q -F -x -e "$2 $apk" $table 2>/dev/null; then echo "apk $apk"
  elif why=$(unfit); then echo "no $why"
  elif [ -n "$mise" ] && spent; then echo "no mise's $mise did not run here"
  else exit 1; fi
  exit
fi
# What is recorded reads as well without root.
if [ "${1-}" = list ] || [ "${1-}" = ls ]; then
  for state in $tools/state/* $ours/*; do
    [ -f "$state" ] || continue
    read -r source package version <"$state"
    only=
    if [[ $state == "$ours"/* ]]; then
      ! grep -q '^apk ' "$tools/state/${state##*/}" 2>/dev/null || continue
      only='  this session only'
    fi
    printf '%-14s %-5s %s %s%s\n' "${state##*/}" "$source" "$package" "$version" "$only"
  done
  exit 0
fi
[ "${1-}" != bring ] || [ -w $tools ] || { fail "${2-} is kept, but bringing it back needs root"; exit 127; }
mkdir -p $tools/bin $tools/state $tools/apk 2>/dev/null && [ -w $tools ] || { fail "can't write $tools: pkg needs a session that is root"; exit 1; }

case ${1-} in
  install | add)
    shift
    [ $# -gt 0 ] || { echo "$usage" >&2; exit 2; }
    locked
    failed=
    for wanted; do
      install_one "$wanted" 9>&- || failed="$failed ${wanted}"
    done
    [ -z "$failed" ] || {
      # Only a session has the volume, and can be asked for again from outside.
      [ -z "${KIRI_DEBUG_TARGET-}" ] || ! mountpoint -q $tools || { timeout 5 getent hosts dl-cdn.alpinelinux.org >/dev/null 9>&-; } 2>/dev/null ||
        say "no network in this target: from outside, run kiri debug$(printf ' --tools %s' $failed) $KIRI_DEBUG_TARGET"
      exit 1
    }
    ;;
  remove | rm)
    shift
    [ $# -gt 0 ] || { echo "$usage" >&2; exit 2; }
    locked
    code=0
    for name; do
      case $name in -*) fail "$name is no tool's name"; code=1; continue ;; esac
      names "$name"
      reuse
      # Alpine's, installed here, kept, or both; else what mise keeps for all.
      # A removal that fails keeps its records, to try again.
      if [ -f "$mine" ] || grep -q '^apk ' "$state" 2>/dev/null; then
        if [ -f "$mine" ]; then
          read -r _ package _ <"$mine"
          # Never remove a package the toolbox itself needs.
          ! apk info -e "$package" >/dev/null || grep -qxF -e "$package" $base 2>/dev/null ||
            offline quiet "removing $name" apk del --no-network --cache-dir $tools/apk "$package" || { shown; fail "$name was not removed"; code=1; continue; }
          rm -f "$mine"
        fi
        ! grep -q '^apk ' "$state" 2>/dev/null || drop
      elif grep -q '^mise ' "$state" 2>/dev/null; then
        read -r _ package version <"$state"
        quiet "removing $name" mise uninstall "$package@$version" 9>&- || { shown; fail "$name was not removed"; code=1; continue; }
        forget
      else
        fail "pkg did not install $name"
        code=1
        continue
      fi
      echo "$good removed $name" >&2
    done
    exit $code
    ;;
  # For --tools, at a session's start: what Alpine gave the throwaway install
  # comes back from the volume's cache, with no network needed.
  restore)
    shift
    locked
    hush=1
    for wanted; do
      split "$wanted"
      names "$name"
      reuse
      if [ -f "$state" ]; then
        read -r source package _ <"$state"
        [ "$source" = apk ] || continue
        apk=$package
      else
        # One with no program to keep has no record, only its download.
        compgen -G "$tools/apk/$apk-[0-9]*.apk" >/dev/null || continue
      fi
      before=$(listed)
      # apk warns of the repositories it can't reach, even told not to: only a failure is worth saying.
      if cached; then
        keep_apk "$(brought "$before")"
      else
        say "could not bring back $package: $(cat "$log")"
      fi
    done
    ;;
  # What a stub runs.
  bring)
    bring "${2-}"
    exit
    ;;
  *)
    echo "$usage" >&2
    exit 2
    ;;
esac
