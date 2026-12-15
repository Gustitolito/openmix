#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "Usage: $0 <version> <bin_dir> <out_dir>" >&2
  exit 1
fi

raw_version="$1"
bin_dir="$2"
out_dir="$3"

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

mkdir -p "${out_dir}"
work_dir="$(mktemp -d)"
trap 'rm -rf "${work_dir}"' EXIT

pkg_root="${work_dir}/openmix_${deb_version}_amd64"
mkdir -p \
  "${pkg_root}/DEBIAN" \
  "${pkg_root}/usr/bin" \
  "${pkg_root}/usr/share/applications" \
  "${pkg_root}/usr/share/metainfo" \
  "${pkg_root}/usr/share/icons/hicolor/scalable/apps" \
  "${pkg_root}/usr/share/doc/openmix/deploy/openmix-call"

install -m 0755 "${bin_dir}/openmix" "${pkg_root}/usr/bin/openmix"
install -m 0755 "${bin_dir}/openmix-call-server" "${pkg_root}/usr/bin/openmix-call-server"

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
install -m 0644 "${repo_root}/LICENSE" "${pkg_root}/usr/share/doc/openmix/copyright"
install -m 0644 \
  "${repo_root}/deploy/openmix-call/README.md" \
  "${pkg_root}/usr/share/doc/openmix/deploy/openmix-call/README.md"

installed_size="$(du -sk "${pkg_root}/usr" | awk '{print $1}')"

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
Recommends: ffmpeg, xdg-desktop-portal, gstreamer1.0-pipewire, gstreamer1.0-tools, gstreamer1.0-plugins-base
Description: Live video production switcher, audio mixer, and broadcast studio
 OpenMix is an open-source, cross-platform live video production studio
 built in Rust with GPU-accelerated compositing, multi-bus audio mixing,
 animated titles, instant replay, ISO recording, SRT/RTMP streaming, and
 WebRTC guest calls (OpenMix Call).
EOF

chmod 0755 "${pkg_root}/DEBIAN"
chmod 0644 "${pkg_root}/DEBIAN/control"

deb_file="${out_dir}/openmix_${deb_version}_amd64.deb"
dpkg-deb --build --root-owner-group "${pkg_root}" "${deb_file}"
echo "Built Debian package: ${deb_file}"
