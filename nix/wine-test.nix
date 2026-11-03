# The Windows test suite under Wine: `nix run .#wine-test -- [out dir]`.
#
# Runs the Windows bundles (the release build, symbols split off) in a fresh
# Wine prefix on a virtual X server, with Mesa's software Vulkan (lavapipe), so
# it needs no GPU and no Windows machine:
#
#   clap-validator     CLAP conformance (clap-validator.exe)
#   pluginval          VST3 conformance, strictness 5, without the GUI tests
#                      (includes Steinberg's VST3 validator)
#   pluginval-editor   pluginval's editor tests (VST3, wgpu on Vulkan). Not gating: the editor
#                      opens (plugin.log: "editor: open") but pluginval never finishes the
#                      test under Wine; the same test passes natively on Linux
#   editor-vulkan      hostcheck.exe gui: the CLAP editor opened and closed in
#                      a loop, 2 instances, scales 1, 1.25, 1.5 (wgpu on Vulkan)
#   editor-dx12        the same on DirectX 12 (vkd3d). Wine's HLSL compiler lacks
#                      shader model 5.1 resource arrays, so iced's pipelines fail
#                      there: the editor must survive that (a wgpu report, no crash)
#   capture-*          a test panic, a test access violation and a test wgpu
#                      error must each leave a crash report
#
# The out dir gets each step's output, the plugin's log, every crash report
# with its frames resolved (symbolize), and summary.txt. The exit code is the
# number of failed gating steps.
{ pkgs, windows, hostcheck-windows, symbolize }:
let
  wine = pkgs.wineWow64Packages.full;
  pluginval = pkgs.fetchzip {
    url = "https://github.com/Tracktion/pluginval/releases/download/v2.0.0-beta3/pluginval_Windows.zip";
    hash = "sha256-EhdfuxqNnEgYX9Fnl1ee6j7OcoFSAqG8eIQGe/XY2xQ=";
    stripRoot = false;
  };
  clap-validator = pkgs.fetchzip {
    url = "https://github.com/free-audio/clap-validator/releases/download/0.4.1/clap-validator-0.4.1-127-g152b982-windows.zip";
    hash = "sha256-5CqHK7nDeIB8CgQNm41O1v+cFA6Y/vzT4vEw0YTPU64=";
    stripRoot = false;
  };
in
pkgs.writeShellScript "mesh-vst-wine-test" ''
  set -u
  out="$(realpath -m "''${1:-wine-test-out}")"
  rm -rf "$out"
  mkdir -p "$out/reports"
  work="$(mktemp -d)"
  trap 'WINEPREFIX="$work/prefix" ${wine}/bin/wineserver -k 2>/dev/null; rm -rf "$work"' EXIT

  export WINEPREFIX="$work/prefix" WINEDEBUG=-all WINEDLLOVERRIDES="mscoree,mshtml="
  export VK_DRIVER_FILES="${pkgs.mesa}/share/vulkan/icd.d/lvp_icd.x86_64.json"
  export LD_LIBRARY_PATH="${pkgs.vulkan-loader}/lib"
  export PATH="${pkgs.lib.makeBinPath [ wine pkgs.xvfb-run pkgs.coreutils pkgs.gnugrep pkgs.gnused pkgs.findutils pkgs.jq ]}:$PATH"

  cp -r "${windows}/clap/mesh vst.clap" "${windows}/vst3/mesh vst.vst3" "$work/"
  chmod -R u+w "$work"
  clap="Z:$work/mesh vst.clap"
  vst3="Z:$work/mesh vst.vst3"

  echo "wine prefix: setting up"
  xvfb-run -a wineboot -i >/dev/null 2>&1
  # No crash debugger: a crashed program ends instead of waiting in winedbg.
  wine reg delete 'HKLM\Software\Microsoft\Windows NT\CurrentVersion\AeDebug' /v Debugger /f >/dev/null 2>&1
  local_dir="$(find "$WINEPREFIX/drive_c/users" -maxdepth 4 -type d -path '*AppData/Local' | head -1)"
  reports="$local_dir/mesh-vst/reports"

  failed=0
  summary="$out/summary.txt"
  : > "$summary"

  # run NAME GATING TIMEOUT COMMAND...: output to $out/NAME.txt; a step fails
  # on a non-zero exit, a timeout, or a panic in its output.
  run() {
    name=$1 gating=$2 limit=$3; shift 3
    echo "== $name"
    start=$(date +%s)
    timeout "$limit" xvfb-run -a -s "-screen 0 1280x800x24" "$@" > "$out/$name.raw" 2>&1
    code=$?
    grep -v "pci id for fd\|libEGL warning\|X connection to\|^$" "$out/$name.raw" > "$out/$name.txt"
    rm -f "$out/$name.raw"
    secs=$(( $(date +%s) - start ))
    verdict=PASS
    if [ $code -eq 124 ]; then verdict="FAIL (timeout after ''${limit}s)"
    elif grep -q "panicked\|VALIDATION CRASHED\|HANG:" "$out/$name.txt"; then verdict="FAIL (crash, exit $code)"
    elif [ $code -ne 0 ]; then verdict="FAIL (exit $code)"; fi
    case "$verdict" in
      FAIL*) if [ "$gating" = yes ]; then failed=$((failed + 1)); else verdict="$verdict, not gating"; fi ;;
    esac
    printf '%-18s %-40s %4ss\n' "$name" "$verdict" "$secs" | tee -a "$summary"
  }

  # The reports a step left, moved into the out dir under its name.
  take_reports() {
    n=0
    for f in "$reports"/*.json "$reports"/*.crash; do
      [ -f "$f" ] || continue
      case "$(basename "$f")" in session-*) continue ;; esac
      cp "$f" "$out/reports/$1-$(basename "$f")"
      n=$((n + 1))
    done
    rm -rf "$reports"
    echo "$n"
  }

  run clap-validator yes 900 wine ${clap-validator}/clap-validator.exe validate "$clap"
  take_reports clap-validator >/dev/null
  run pluginval yes 1200 wine ${pluginval}/pluginval.exe validate --strictness-level 5 --skip-gui-tests --timeout-ms 900000 "$vst3"
  take_reports pluginval >/dev/null
  WGPU_BACKEND=vulkan run pluginval-editor no 300 wine ${pluginval}/pluginval.exe validate --strictness-level 5 --timeout-ms 240000 "$vst3"
  take_reports pluginval-editor >/dev/null
  WGPU_BACKEND=vulkan run editor-vulkan yes 600 wine ${hostcheck-windows}/bin/hostcheck.exe gui "$clap" --cycles 6 --instances 2
  take_reports editor-vulkan >/dev/null
  WGPU_BACKEND=dx12 run editor-dx12 yes 600 wine ${hostcheck-windows}/bin/hostcheck.exe gui "$clap" --cycles 2 --instances 1
  take_reports editor-dx12 >/dev/null

  # The capture: each test crash must leave its report.
  for kind in panic native wgpu; do
    MESH_VST_TEST_CRASH=$kind WGPU_BACKEND=vulkan timeout 120 xvfb-run -a wine ${hostcheck-windows}/bin/hostcheck.exe gui "$clap" --cycles 1 --instances 1 > "$out/capture-$kind.txt" 2>&1
    case $kind in native) want="native-*.crash" ;; *) want="*-$kind-*.json" ;; esac
    if ls $reports/$want > /dev/null 2>&1; then verdict=PASS; else verdict="FAIL (no report)"; failed=$((failed + 1)); fi
    take_reports "capture-$kind" >/dev/null
    printf '%-18s %-40s\n' "capture-$kind" "$verdict" | tee -a "$summary"
  done

  # Resolve every report's frames against the release's debug files.
  for f in "$out"/reports/*; do
    [ -f "$f" ] || continue
    case "$f" in *.txt) continue ;; esac
    ${symbolize} "$f" > "$f.txt" 2>&1 || true
  done
  cp "$local_dir/mesh-vst/mesh-vst.log" "$out/plugin.log" 2>/dev/null || true

  {
    echo
    echo "reports: $(find "$out/reports" -type f ! -name '*.txt' | wc -l) (resolved: reports/*.txt)"
    echo "failed gating steps: $failed"
  } | tee -a "$summary"
  echo "out: $out"
  exit "$failed"
''
