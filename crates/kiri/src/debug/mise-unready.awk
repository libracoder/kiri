# mise's tools `pkg` must not offer on this machine, "TOOL why" a line, from the
# aqua registry mise's binary carries, so with no network. Reads `mise registry`,
# then `strings` of mise; `-v arch=amd64` or `arm64`. A tool is listed only
# where the rule for its newest versions gives no download for the machine,
# only a glibc one, or one mise would have to build.
FILENAME == ARGV[1] {
  split($2, backend, "[")
  if (sub(/^aqua:/, "", backend[1])) names[backend[1]] = names[backend[1]] " " $1
  next
}

# A package: its fields are s=0's, those of its version override s=1, 2...
function start() {
  open = 1
  id = owner = repo = constraint = ""
  s = last = newest = 0
  into = ""
  split("", kind); split("", envs); split("", gnu); split("", musl)
  split("", count); split("", os); split("", machine); split("", ognu); split("", omusl)
}

# Whether "supported_envs" (" linux darwin/arm64") leave this machine out.
function out(list) {
  return list != "" && list !~ (" (all|linux|" arch "|linux/" arch ")( |$)")
}

function flush(    name, i, n, list, w, type, only, o, over, glibc, why) {
  name = id != "" ? id : owner "/" repo
  if (!open || !(name in names)) { open = 0; return }
  open = 0
  # What the newest versions take: the package's own fields, unless it says
  # they are the override whose constraint is "true", or else the last one.
  w = constraint == "false" ? (newest ? newest : last) : 0
  type = kind[w] != "" ? kind[w] : kind[0]
  only = envs[w] != "" ? envs[w] : envs[0]
  glibc = gnu[w] && !musl[w]
  over = count[w] ? w : 0
  for (o = 1; o <= count[over]; o++) {
    if ((os[over, o] != "" && os[over, o] != "linux") || (machine[over, o] != "" && machine[over, o] != arch)) continue
    if (omusl[over, o]) glibc = 0
    else if (ognu[over, o]) glibc = 1
  }
  n = split(names[name], list, " ")
  for (i = 1; i <= n; i++) {
    if (out(only)) {
      why = substr(only, 2)
      gsub(/ /, ", ", why)
      print list[i], "mise has " list[i] " for " why " only"
    } else if (type == "cargo" || type == "go_install") print list[i], "mise would build " list[i] " from source"
    else if (glibc) print list[i], "mise's " list[i] " is built for glibc"
  }
}

function value(    v) {
  v = $0
  sub(/^[^:]*:[ \t]*/, "", v)
  gsub(/["']/, "", v)
  return v
}

/# yaml-language-server:/ || /^packages:/ { flush(); start(); next }
!open { next }
# Anything that is no YAML ends the file's text.
$0 !~ /^[ \t]*(#|$|[A-Za-z0-9_.-]+:|- )/ { flush(); next }
/^  - / && (id != "" || repo != "") { flush(); start() }
s == 0 && /^  (- |  )name: / { if (id == "") id = value(); next }
s == 0 && /^  (- |  )type: / { kind[0] = value(); next }
s == 0 && /^  (- |  )repo_owner: / { owner = value(); next }
s == 0 && /^  (- |  )repo_name: / { repo = value(); next }
/^    version_constraint: / { constraint = value(); next }
/^      - version_constraint:/ { s = ++last; if (value() == "true") newest = s; into = ""; next }
s > 0 && /^        type: / { kind[s] = value(); next }
/^    supported_envs:/ || /^        supported_envs:/ { into = "envs"; next }
/^    overrides:/ || /^        overrides:/ { into = "overrides"; next }
# A list's item, of the package or of one of its overrides.
into == "envs" && $0 ~ (s ? "^          - " : "^      - ") {
  v = $0
  sub(/^[ \t]*-[ \t]+/, "", v)
  sub(/[ \t]*#.*$/, "", v)
  gsub(/["']/, "", v)
  envs[s] = envs[s] " " v
  next
}
into == "overrides" {
  if ($0 ~ (s ? "^          - " : "^      - ")) count[s]++
  o = count[s]
  if ($0 ~ /goos:/) os[s, o] = value()
  if ($0 ~ /goarch:/) machine[s, o] = value()
  if ($0 ~ /unknown-linux-gnu/) ognu[s, o] = 1
  if ($0 ~ /musl/) omusl[s, o] = 1
  if ($0 ~ (s ? "^        [a-z]" : "^    [a-z]")) into = ""
  else next
}
$0 ~ (s ? "^        [a-z]" : "^    [a-z]") { into = "" }
/unknown-linux-gnu/ { gnu[s] = 1 }
/musl/ { musl[s] = 1 }
END { flush() }
