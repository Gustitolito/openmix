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

for tool in codesign hdiutil; do
  if ! command -v "${tool}" >/dev/null 2>&1; then
    echo "Error: required macOS tool not found in PATH: ${tool}" >&2
    exit 1
  fi
done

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

dmg_stage="${work_dir}/dmg-root"
app_dir="${dmg_stage}/OpenMix.app"
contents_dir="${app_dir}/Contents"
macos_dir="${contents_dir}/MacOS"
ffmpeg_bundle_dir="${macos_dir}/ffmpeg"
resources_dir="${contents_dir}/Resources"
docs_dir="${resources_dir}/docs"

mkdir -p "${macos_dir}" "${ffmpeg_bundle_dir}" "${resources_dir}" "${docs_dir}/deploy/openmix-call"

install -m 0755 "${bin_dir}/openmix" "${macos_dir}/openmix"
install -m 0755 "${bin_dir}/openmix-call-server" "${macos_dir}/openmix-call-server"
install -m 0755 "${ffmpeg_dir}/ffmpeg" "${ffmpeg_bundle_dir}/ffmpeg"
install -m 0755 "${ffmpeg_dir}/ffprobe" "${ffmpeg_bundle_dir}/ffprobe"
while IFS= read -r -d '' extra_file; do
  extra_name="$(basename "${extra_file}")"
  if [[ "${extra_name}" != "ffmpeg" && "${extra_name}" != "ffprobe" ]]; then
    install -m 0644 "${extra_file}" "${ffmpeg_bundle_dir}/${extra_name}"
  fi
done < <(find "${ffmpeg_dir}" -maxdepth 1 -type f -print0)

sed "s/@VERSION@/${clean_version}/g" "${script_dir}/Info.plist.template" > "${contents_dir}/Info.plist"
chmod 0644 "${contents_dir}/Info.plist"

svg_icon="${repo_root}/packaging/icons/openmix.svg"
install -m 0644 "${svg_icon}" "${resources_dir}/openmix.svg"

# Best-effort .icns generation from the canonical Apache-2.0 SVG icon
if command -v sips >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1; then
  icon_work="${work_dir}/icon"
  iconset_dir="${icon_work}/openmix.iconset"
  base_png="${icon_work}/openmix-1024.png"
  mkdir -p "${iconset_dir}"

  if command -v rsvg-convert >/dev/null 2>&1; then
    rsvg-convert -w 1024 -h 1024 "${svg_icon}" -o "${base_png}" || true
  elif command -v magick >/dev/null 2>&1; then
    magick -background none -density 384 "${svg_icon}" -resize 1024x1024 "${base_png}" || true
  elif command -v qlmanage >/dev/null 2>&1; then
    qlmanage -t -s 1024 -o "${icon_work}" "${svg_icon}" >/dev/null 2>&1 || true
    if [[ -f "${icon_work}/openmix.svg.png" ]]; then
      mv "${icon_work}/openmix.svg.png" "${base_png}"
    fi
  fi

  if [[ -f "${base_png}" ]]; then
    for size in 16 32 128 256 512; do
      double_size=$((size * 2))
      sips -z "${size}" "${size}" "${base_png}" --out "${iconset_dir}/icon_${size}x${size}.png" >/dev/null
      sips -z "${double_size}" "${double_size}" "${base_png}" --out "${iconset_dir}/icon_${size}x${size}@2x.png" >/dev/null
    done
    iconutil -c icns "${iconset_dir}" -o "${resources_dir}/openmix.icns"
  else
    echo "Note: SVG rasterizer unavailable; keeping openmix.svg in Contents/Resources" >&2
  fi
fi

install -m 0644 "${repo_root}/README.md" "${docs_dir}/README.md"
install -m 0644 "${repo_root}/INSTALAR.md" "${docs_dir}/INSTALAR.md"
install -m 0644 "${repo_root}/CHANGELOG.md" "${docs_dir}/CHANGELOG.md"
install -m 0644 "${repo_root}/crates/openmix-ui/fonts/FONT-LICENSES.txt" "${docs_dir}/FONT-LICENSES.txt"
install -m 0644 "${repo_root}/LICENSE" "${docs_dir}/LICENSE"
install -m 0644 \
  "${repo_root}/deploy/openmix-call/README.md" \
  "${docs_dir}/deploy/openmix-call/README.md"

# Ad-hoc sign bundled executables and bundle so Apple Silicon executes cleanly
codesign --force --sign - "${ffmpeg_bundle_dir}/ffmpeg"
codesign --force --sign - "${ffmpeg_bundle_dir}/ffprobe"
codesign --force --sign - "${macos_dir}/openmix-call-server"
codesign --force --deep --sign - "${app_dir}"
codesign --verify --deep --strict "${app_dir}"

ln -s /Applications "${dmg_stage}/Applications"

dmg_file="${out_dir}/openmix-v${clean_version}-aarch64-apple-darwin.dmg"
hdiutil create \
  -volname "OpenMix" \
  -srcfolder "${dmg_stage}" \
  -ov \
  -format UDZO \
  "${dmg_file}"

echo "Built macOS disk image: ${dmg_file}"
