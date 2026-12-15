#!/usr/bin/env bash
set -euo pipefail

if [[ $# -lt 3 || $# -gt 4 ]]; then
  echo "Usage: $0 <version> <bin_dir> <out_dir> [ffmpeg_dir]" >&2
  exit 1
fi

raw_version="$1"
bin_dir="$2"
out_dir="$3"
ffmpeg_dir="${4:-${bin_dir}/ffmpeg}"

clean_version="${raw_version#v}"
if [[ ! "$clean_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
  echo "Error: invalid version '${raw_version}' (expected e.g. 1.0.0 or v1.0.0)" >&2
  exit 1
fi

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "${script_dir}/../.." && pwd)"

appimagetool_bin="${APPIMAGETOOL:-appimagetool}"
if [[ "${appimagetool_bin}" == */* ]]; then
  if [[ ! -x "${appimagetool_bin}" ]]; then
    echo "Error: APPIMAGETOOL is not executable: ${appimagetool_bin}" >&2
    exit 1
  fi
else
  if ! command -v "${appimagetool_bin}" >/dev/null 2>&1; then
    echo "Error: '${appimagetool_bin}' not found in PATH. Set APPIMAGETOOL or install appimagetool." >&2
    exit 1
  fi
  appimagetool_bin="$(command -v "${appimagetool_bin}")"
fi

for bin_name in openmix openmix-call-server; do
  if [[ ! -f "${bin_dir}/${bin_name}" ]]; then
    echo "Error: required binary not found: ${bin_dir}/${bin_name}" >&2
    exit 1
  fi
done

for ff_name in ffmpeg ffprobe LICENSE.txt; do
  if [[ ! -f "${ffmpeg_dir}/${ff_name}" ]]; then
    echo "Error: required bundled LGPL FFmpeg file not found: ${ffmpeg_dir}/${ff_name}" >&2
    exit 1
  fi
done

mkdir -p "${out_dir}"
work_dir="$(mktemp -d)"
trap 'rm -rf "${work_dir}"' EXIT

appdir="${work_dir}/OpenMix.AppDir"
mkdir -p \
  "${appdir}/usr/bin/ffmpeg" \
  "${appdir}/usr/share/applications" \
  "${appdir}/usr/share/metainfo" \
  "${appdir}/usr/share/icons/hicolor/scalable/apps" \
  "${appdir}/usr/share/doc/openmix/deploy/openmix-call"

install -m 0755 "${bin_dir}/openmix" "${appdir}/usr/bin/openmix"
install -m 0755 "${bin_dir}/openmix-call-server" "${appdir}/usr/bin/openmix-call-server"
install -m 0755 "${ffmpeg_dir}/ffmpeg" "${appdir}/usr/bin/ffmpeg/ffmpeg"
install -m 0755 "${ffmpeg_dir}/ffprobe" "${appdir}/usr/bin/ffmpeg/ffprobe"
while IFS= read -r -d '' extra_file; do
  extra_name="$(basename "${extra_file}")"
  if [[ "${extra_name}" != "ffmpeg" && "${extra_name}" != "ffprobe" ]]; then
    install -m 0644 "${extra_file}" "${appdir}/usr/bin/ffmpeg/${extra_name}"
  fi
done < <(find "${ffmpeg_dir}" -maxdepth 1 -type f -print0)

install -m 0644 \
  "${script_dir}/io.github.gustitolito.OpenMix.desktop" \
  "${appdir}/usr/share/applications/io.github.gustitolito.OpenMix.desktop"
install -m 0644 \
  "${script_dir}/io.github.gustitolito.OpenMix.desktop" \
  "${appdir}/io.github.gustitolito.OpenMix.desktop"

install -m 0644 \
  "${script_dir}/io.github.gustitolito.OpenMix.metainfo.xml" \
  "${appdir}/usr/share/metainfo/io.github.gustitolito.OpenMix.metainfo.xml"

install -m 0644 \
  "${repo_root}/packaging/icons/openmix.svg" \
  "${appdir}/usr/share/icons/hicolor/scalable/apps/io.github.gustitolito.OpenMix.svg"
install -m 0644 \
  "${repo_root}/packaging/icons/openmix.svg" \
  "${appdir}/io.github.gustitolito.OpenMix.svg"
ln -s "io.github.gustitolito.OpenMix.svg" "${appdir}/.DirIcon"

install -m 0644 "${repo_root}/README.md" "${appdir}/usr/share/doc/openmix/README.md"
install -m 0644 "${repo_root}/INSTALAR.md" "${appdir}/usr/share/doc/openmix/INSTALAR.md"
install -m 0644 "${repo_root}/CHANGELOG.md" "${appdir}/usr/share/doc/openmix/CHANGELOG.md"
install -m 0644 "${repo_root}/crates/openmix-ui/fonts/FONT-LICENSES.txt" "${appdir}/usr/share/doc/openmix/FONT-LICENSES.txt"
install -m 0644 "${repo_root}/LICENSE" "${appdir}/usr/share/doc/openmix/LICENSE"
install -m 0644 \
  "${repo_root}/deploy/openmix-call/README.md" \
  "${appdir}/usr/share/doc/openmix/deploy/openmix-call/README.md"

cat > "${appdir}/AppRun" <<'EOF'
#!/bin/sh
set -eu
HERE="$(dirname "$(readlink -f "$0")")"
export PATH="${HERE}/usr/bin:${PATH}"
if [ "${1:-}" = "--call-server" ]; then
  shift
  exec "${HERE}/usr/bin/openmix-call-server" "$@"
fi
exec "${HERE}/usr/bin/openmix" "$@"
EOF
chmod 0755 "${appdir}/AppRun"

out_file="${out_dir}/openmix-v${clean_version}-x86_64.AppImage"
extra_args=()
case "$(basename "${appimagetool_bin}")" in
  *.AppImage)
    extra_args+=(--appimage-extract-and-run)
    ;;
esac

ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "${appimagetool_bin}" \
  ${extra_args[@]+"${extra_args[@]}"} \
  "${appdir}" \
  "${out_file}"

chmod 0755 "${out_file}"
echo "Built AppImage: ${out_file}"
