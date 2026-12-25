#!/bin/bash
# Writes the fixtures next to this script, with ffmpeg 9.1 from Homebrew. They
# are synthetic and committed, so the tests do not need ffmpeg.
set -euo pipefail
cd "$(dirname "$0")"
ff() { ffmpeg -v error -y -fflags +bitexact "$@"; }

# Half a second of black, then four quarters: red, green, blue and gray.
quarters() {
  local size=$1 rate=$2 length=$3
  local half=$((${size%x*} / 2))x$((${size#*x} / 2))
  echo "color=c=0xC02020:s=$half:r=$rate:d=$length[a];color=c=0x20A040:s=$half:r=$rate:d=$length[b];\
color=c=0x2040C0:s=$half:r=$rate:d=$length[c];color=c=0x808080:s=$half:r=$rate:d=$length[d];\
[a][b]hstack[t];[c][d]hstack[u];[t][u]vstack,format=gbrp"
}
black() { echo "drawbox=enable='lt(t,0.5)':color=black:t=fill"; }
to709() { echo "scale=out_color_matrix=bt709:out_range=${1:-tv},format=${2:-yuv420p},setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709"; }
x264=(-c:v libx264 -preset veryslow -flags +bitexact)

ff -f lavfi -i "$(quarters 320x192 24 2),$(black),$(to709)" "${x264[@]}" -g 12 -bf 3 h264.mkv
ff -i h264.mkv -c copy h264.mp4
ff -i h264.mkv -c copy h264.mov
# A recording that was never finished: no index, duration or cluster sizes.
ff -i h264.mkv -c copy -f matroska -live 1 -cluster_time_limit 400 live.mkv
for turn in 90 180 270; do
  # The option turns the other way round.
  ff -display_rotation:v:0 -$turn -i h264.mp4 -c copy turned-$turn.mov
done
ff -display_rotation:v:0 -90 -i h264.mkv -c copy turned-90.mkv
# Begins between two keyframes, so an edit list hides the first frames.
ff -ss 0.75 -i h264.mp4 -c copy trimmed.mp4
# One keyframe, and black until the 12th frame.
ff -f lavfi -i "$(quarters 320x192 24 1),$(black),$(to709)" "${x264[@]}" -g 99 -bf 0 one-key.mp4
ff -f lavfi -i "$(quarters 320x192 24 1),$(to709 pc)" "${x264[@]}" full-range.mp4
# Standard definition with wide pixels and no word about its colors.
ff -f lavfi -i "$(quarters 352x288 24 1),scale=out_color_matrix=bt601:out_range=tv,format=yuv420p,setsar=16/11,setparams=colorspace=unknown:range=unknown" "${x264[@]}" untagged-wide.mp4
ff -i untagged-wide.mp4 -c copy untagged-wide.mkv
x265=(-c:v libx265 -preset slow -tag:v hvc1 -flags +bitexact)
quiet="log-level=error:info=0"
ff -f lavfi -i "$(quarters 320x192 24 1),$(to709 tv yuv420p10le)" "${x265[@]}" -x265-params "$quiet:keyint=12" hevc10.mkv
for curve in smpte2084 arib-std-b67; do
  ff -f lavfi -i "$(quarters 320x192 24 1),scale=out_transfer=$curve:out_primaries=bt2020:out_color_matrix=bt2020nc:out_range=tv,format=yuv420p10le" \
    "${x265[@]}" -x265-params "$quiet:keyint=12" "$([ $curve = smpte2084 ] && echo pq || echo hlg).mkv"
done
ff -i pq.mkv -c copy -tag:v hvc1 pq.mp4
ff -i hlg.mkv -c copy -tag:v hvc1 hlg.mp4
ff -f lavfi -i "$(quarters 320x192 24 1),$(to709)" -c:v libsvtav1 -preset 6 -crf 30 -svtav1-params "lp=1" av1.mkv 2>/dev/null
ff -f lavfi -i "sine=d=0.2" -c:a aac sound-only.mp4
ff -i sound-only.mp4 -c copy sound-only.mkv
ls -l
