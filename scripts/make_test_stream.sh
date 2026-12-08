#!/bin/bash
# Genera un DASH cifrado con ClearKey de prueba con Shaka Packager (Docker).
# Uso: make_test_stream.sh <directorio-vacío> [segundos]  -> deja <dir>/pk/manifest.mpd
# Clave: 0123456789abcdef0123456789abcdef:fedcba9876543210fedcba9876543210
set -e
T=$1; D=${2:-60}; mkdir -p "$T/pk"
ffmpeg -hide_banner -loglevel error -y -f lavfi -i testsrc=size=320x240:rate=25 -f lavfi -i sine=frequency=440 -t "$D" \
  -c:v libx264 -g 50 -keyint_min 50 -sc_threshold 0 -pix_fmt yuv420p -c:a aac -metadata:s:a:0 language=spa "$T/src.mp4"
sudo docker run --rm --user "$(id -u):$(id -g)" -v "$T":/w google/shaka-packager:latest packager \
 'in=/w/src.mp4,stream=video,init_segment=/w/pk/v-init.mp4,segment_template=/w/pk/v-$Time$.m4s' \
 'in=/w/src.mp4,stream=audio,language=spa,init_segment=/w/pk/a-init.mp4,segment_template=/w/pk/a-$Time$.m4s' \
 --enable_raw_key_encryption --keys label=:key_id=0123456789abcdef0123456789abcdef:key=fedcba9876543210fedcba9876543210 \
 --protection_scheme cenc --segment_duration 2 --generate_static_live_mpd --mpd_output /w/pk/manifest.mpd >/dev/null 2>&1
