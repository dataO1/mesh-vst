# Resolve a crash report's frames to functions and source lines:
#   nix run .#symbolize -- report.json [debug file]
# The frames are offsets in the plugin's module. Windows reports resolve
# against this build's split debug files (or the given one, e.g. from a
# release's mesh-vst-windows-x86_64-debug-symbols.zip for an older version).
{ pkgs, windows }:
let
  binutils = pkgs.pkgsCross.mingwW64.buildPackages.binutils-unwrapped;
  prefix = "${binutils}/bin/x86_64-w64-mingw32-";
in
pkgs.writeShellScript "mesh-vst-symbolize" ''
  set -eu
  report=$1
  export PATH="${pkgs.lib.makeBinPath [ pkgs.jq pkgs.gawk pkgs.coreutils ]}:$PATH"
  if [ "''${report##*.}" = crash ]; then
    # A native crash file not yet turned into a report.
    kind=native format=CLAP version=? message="$(head -1 "$report")"
    frames=$(sed -n 's/^frames=//p' "$report")
    [ -n "$frames" ] || frames=$(sed -n 's/^offset=//p' "$report")
  else
    kind=$(jq -r .kind "$report")
    format=$(jq -r .meta.format "$report")
    version=$(jq -r .meta.plugin_version "$report")
    message=$(jq -r .message "$report")
    frames=$(jq -r '.frames[]' "$report")
    case "$(jq -r .meta.os "$report")" in
      Windows*) ;;
      *) echo "only Windows reports resolve here (the Linux bundles carry no symbols)"; exit 1 ;;
    esac
  fi
  case "$format" in VST3) name=vst3 ;; *) name=clap ;; esac
  debug=''${2:-${windows}/debug/mesh-vst.$name.debug}
  echo "$kind: $message"
  echo "mesh vst $version ($format), symbols: $debug"
  base=$(${prefix}objdump -p "$debug" | awk '/^ImageBase/{print $2}')
  i=0
  for off in $frames; do
    # Return addresses point after the call: step back into it.
    addr=$(printf '0x%x' $(( 0x$base + off - (i > 0 ? 1 : 0) )))
    printf '#%-2d %s  ' "$i" "$off"
    ${prefix}addr2line -e "$debug" -f -C -i -p "$addr" | sed '2,$s/^/      /'
    i=$((i + 1))
  done
''
