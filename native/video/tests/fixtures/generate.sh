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
# Red for a second, and green ten seconds after the start. Between them the last
# red frame stays. The parts begin while it does.
hold="color=c=0xC02020:s=320x192:r=30:d=1[a];color=c=0x20A040:s=320x192:r=30:d=1[b];[a][b]concat,setpts='PTS+gte(N,30)*9/TB',$(to709)"
ff -f lavfi -i "$hold" -fps_mode passthrough "${x264[@]}" -g 999 -bf 0 hold.mp4
ff -i hold.mp4 -c copy hold.mkv
python3 edit.py hold.mp4 hold-part.mp4 edit 5000 6000
python3 edit.py hold.mp4 hold-still.mp4 edit 5000 3000
# One keyframe. The part that is left begins after the bright bars were replaced,
# by the four quarters or by black.
bars="testsrc2=s=320x192:r=30:d=3"
ff -f lavfi -i "$(quarters 320x192 30 2),setsar=1[q];$bars,format=gbrp,setsar=1[p];[p][q]concat,$(to709)" "${x264[@]}" -g 999 -bf 0 -sc_threshold 0 long.mp4
python3 edit.py long.mp4 cut-bars.mp4 edit 3600 1400
ff -f lavfi -i "color=c=black:s=320x192:r=30:d=1,format=gbrp,setsar=1[q];$bars,format=gbrp,setsar=1[p];[p][q]concat,$(to709)" "${x264[@]}" -g 999 -bf 0 -sc_threshold 0 long.mp4
python3 edit.py long.mp4 cut-to-black.mp4 edit 3200 800
rm long.mp4
# More frames in front of the cut than a poster decodes.
ff -f lavfi -i "color=c=0x20A040:s=64x64:r=30:d=45,$(to709)" "${x264[@]}" -g 9999 -bf 0 long.mp4
python3 edit.py long.mp4 cut-late.mp4 edit 42000 1000
rm long.mp4
# The first half second, which ends in front of a keyframe.
python3 edit.py h264.mp4 cut-end.mp4 edit 0 500
python3 edit.py h264.mp4 spoiled.mp4 spoil
python3 edit.py h264.mp4 huge.mp4 size 32767 32767
# The picture is 320x192 in a wide magenta frame that is not to be shown.
ff -f lavfi -i "$(quarters 320x192 24 1),pad=352:240:24:40:magenta,$(to709)" "${x264[@]}" framed.mp4
python3 edit.py framed.mp4 framed-size.mp4 size 320 192
python3 edit.py framed-size.mp4 cropped.mp4 crop 320 192 8 16
python3 edit.py framed.mp4 cropped-full-size.mp4 crop 320 192 8 16
rm framed.mp4 framed-size.mp4
ff -i cropped.mp4 -c copy cropped.mkv
# Wide pixels that only the stream knows about.
python3 edit.py untagged-wide.mkv half.mkv rename 54b0 54f0
python3 edit.py half.mkv stream-wide.mkv rename 54ba 54fa
rm half.mkv
for standard in pal:bt470bg ntsc:smpte170m; do
  ff -f lavfi -i "$(quarters 320x192 24 1),scale=out_color_matrix=bt601:out_range=tv,format=yuv420p,setparams=color_primaries=${standard#*:}:color_trc=bt709:colorspace=${standard#*:}" "${x264[@]}" ${standard%:*}.mp4
done
ff -i pal.mp4 -c copy pal.mkv
ff -itsoffset 10 -i h264.mkv -c copy late.mkv
ff -itsoffset 1 -i h264.mp4 -c copy late.mp4
# An unfinished recording that is black for longer than a poster looks at.
ff -f lavfi -i "$(quarters 320x192 24 8),drawbox=enable='lt(t,3.5)':color=black:t=fill,$(to709)" "${x264[@]}" -g 12 -f matroska -live 1 -cluster_time_limit 400 black-live.mkv
# Every frame carries its number: eight bars across the upper half, white for a
# one, with the lowest bit on the left. The lower half stays gray.
count() {
  local size=$1 rate=$2 length=$3 bars=""
  for bit in 0 1 2 3 4 5 6 7; do
    bars+=",drawbox=x=iw*$bit/8:y=0:w=iw/8:h=ih/2:color=white:t=fill:enable='mod(floor(n/$((1 << bit))),2)'"
  done
  echo "color=c=black:s=$size:r=$rate:d=$length,format=gbrp,drawbox=x=0:y=ih/2:w=iw:h=ih/2:color=gray:t=fill$bars"
}
hd=(-g 30 -bf 3 -sc_threshold 0)
ff -f lavfi -i "$(count 1920x1080 30 2),$(to709)" "${x264[@]}" "${hd[@]}" -movflags +faststart count-h264-1080p30.mp4
ff -f lavfi -i "$(count 1920x1080 60 2),$(to709)" "${x264[@]}" "${hd[@]}" count-h264-1080p60.mkv
ff -f lavfi -i "$(count 1920x1080 60 2),$(to709)" "${x265[@]}" -x265-params "$quiet:keyint=30:bframes=3:scenecut=0" count-hevc-1080p60.mov
ff -f lavfi -i "$(count 3840x2160 30 1),$(to709)" "${x265[@]}" -x265-params "$quiet:keyint=15:bframes=3:scenecut=0" count-hevc-4k30.mkv
ff -f lavfi -i "$(count 3840x2160 60 1),$(to709)" "${x264[@]}" "${hd[@]}" count-h264-4k60.mp4
# Frame n is shown after 40 ms for each one before it, and 20 more in odd ones.
vary="setpts='(N*0.04+mod(N,2)*0.02)/TB'"
ff -f lavfi -i "$(count 320x192 25 2),$(to709),settb=1/1000,$vary" -fps_mode passthrough -enc_time_base 1:1000 "${x264[@]}" "${hd[@]}" count-vfr.mp4
ff -i count-vfr.mp4 -c copy count-vfr.mkv
ff -display_rotation:v:0 -90 -i count-h264-1080p30.mp4 -c copy count-turned.mov
# Codecs that macOS does not decode.
ff -f lavfi -i "$(quarters 320x192 24 1),$(to709)" -c:v libvpx-vp9 -b:v 0 -crf 40 -flags +bitexact vp9.mkv
ff -f lavfi -i "$(quarters 320x192 24 0.2),$(to709 tv yuv422p)" -c:v dnxhd -profile:v dnxhr_lb dnxhr.mov
ls -l
