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

# Debian Policy: pre-release hyphen sorts before final release when represented with '~'
deb_version="${clean_version/-/\~}"

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "${script_dir}/../.." && pwd)"

if ! command -v dpkg-deb >/dev/null 2>&1; then
  echo "Error: dpkg-deb not found in PATH" >&2
  exit 1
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

pkg_root="${work_dir}/openmix_${deb_version}_amd64"
mkdir -p \
  "${pkg_root}/DEBIAN" \
  "${pkg_root}/opt/openmix/ffmpeg" \
  "${pkg_root}/usr/bin" \
  "${pkg_root}/usr/share/applications" \
  "${pkg_root}/usr/share/metainfo" \
  "${pkg_root}/usr/share/icons/hicolor/scalable/apps" \
  "${pkg_root}/usr/share/doc/openmix/deploy/openmix-call"

# Install OpenMix binaries and bundled LGPL FFmpeg under /opt/openmix so
# /proc/self/exe resolves to /opt/openmix/openmix (<exe_dir>/ffmpeg/ffmpeg)
# without colliding with a system-installed /usr/bin/ffmpeg.
install -m 0755 "${bin_dir}/openmix" "${pkg_root}/opt/openmix/openmix"
install -m 0755 "${bin_dir}/openmix-call-server" "${pkg_root}/opt/openmix/openmix-call-server"
install -m 0755 "${ffmpeg_dir}/ffmpeg" "${pkg_root}/opt/openmix/ffmpeg/ffmpeg"
install -m 0755 "${ffmpeg_dir}/ffprobe" "${pkg_root}/opt/openmix/ffmpeg/ffprobe"
while IFS= read -r -d '' extra_file; do
  extra_name="$(basename "${extra_file}")"
  if [[ "${extra_name}" != "ffmpeg" && "${extra_name}" != "ffprobe" ]]; then
    install -m 0644 "${extra_file}" "${pkg_root}/opt/openmix/ffmpeg/${extra_name}"
  fi
done < <(find "${ffmpeg_dir}" -maxdepth 1 -type f -print0)

ln -s /opt/openmix/openmix "${pkg_root}/usr/bin/openmix"
ln -s /opt/openmix/openmix-call-server "${pkg_root}/usr/bin/openmix-call-server"

install -m 0644 \
  "${script_dir}/io.github.gustitolito.OpenMix.desktop" \
  "${pkg_root}/usr/share/applications/io.github.gustitolito.OpenMix.desktop"

install -m 0644 \
  "${script_dir}/io.github.gustitolito.OpenMix.metainfo.xml" \
  "${pkg_root}/usr/share/metainfo/io.github.gustitolito.OpenMix.metainfo.xml"

install -m 0644 \
  "${repo_root}/packaging/icons/openmix.svg" \
  "${pkg_root}/usr/share/icons/hicolor/scalable/apps/io.github.gustitolito.OpenMix.svg"

install -m 0644 "${repo_root}/README.md" "${pkg_root}/usr/share/doc/openmix/README.md"
install -m 0644 "${repo_root}/INSTALAR.md" "${pkg_root}/usr/share/doc/openmix/INSTALAR.md"
install -m 0644 "${repo_root}/CHANGELOG.md" "${pkg_root}/usr/share/doc/openmix/CHANGELOG.md"
install -m 0644 "${repo_root}/crates/openmix-ui/fonts/FONT-LICENSES.txt" "${pkg_root}/usr/share/doc/openmix/FONT-LICENSES.txt"
install -m 0644 "${repo_root}/LICENSE" "${pkg_root}/usr/share/doc/openmix/copyright"
install -m 0644 \
  "${repo_root}/deploy/openmix-call/README.md" \
  "${pkg_root}/usr/share/doc/openmix/deploy/openmix-call/README.md"

installed_size="$(du -sk "${pkg_root}/usr" "${pkg_root}/opt" | awk '{sum += $1} END {print sum}')"

cat > "${pkg_root}/DEBIAN/control" <<EOF
Package: openmix
Version: ${deb_version}
Section: video
Priority: optional
Architecture: amd64
Installed-Size: ${installed_size}
Maintainer: OpenMix Contributors <noreply@github.com>
Homepage: https://github.com/Gustitolito/openmix
Depends: libc6, libasound2t64 | libasound2, libvulkan1, libxkbcommon0, libdbus-1-3
Recommends: xdg-desktop-portal, gstreamer1.0-pipewire, gstreamer1.0-tools, gstreamer1.0-plugins-base
Description: Live video production switcher, audio mixer, and broadcast studio
 OpenMix is an open-source, cross-platform live video production studio
 built in Rust with GPU-accelerated compositing, multi-bus audio mixing,
 animated titles, instant replay, ISO recording, SRT/RTMP streaming, and
 WebRTC guest calls (OpenMix Call).
 .
 Includes bundled LGPL v3.0 builds of FFmpeg and FFprobe under
 /opt/openmix/ffmpeg/ (replaceable or overridable via OPENMIX_FFMPEG_PATH).
EOF

chmod 0755 "${pkg_root}/DEBIAN"
chmod 0644 "${pkg_root}/DEBIAN/control"

deb_file="${out_dir}/openmix_${deb_version}_amd64.deb"
dpkg-deb --build --root-owner-group "${pkg_root}" "${deb_file}"
echo "Built Debian package: ${deb_file}"
