#!/usr/bin/env bash
# Downloads the pinned model weights and test fixtures, verifying SHA-256.
# Explicit, developer-run only: the application itself never downloads anything.
set -euo pipefail
cd "$(dirname "$0")/.."
ZOO=48b10fa505aeb51fbd127fc60a5c660040e823b7
MP=https://storage.googleapis.com/mediapipe-assets/tasks/testdata/vision
LFS=https://media.githubusercontent.com/media/opencv/opencv_zoo/$ZOO/models
RAW=https://raw.githubusercontent.com/opencv/opencv_zoo/$ZOO/models

get() { # sha256 dest url
  if [ -f "$2" ] && echo "$1  $2" | sha256sum -c --quiet - 2>/dev/null; then echo "ok      $2"; return; fi
  mkdir -p "$(dirname "$2")"
  curl -fsSL "$3" -o "$2.part"
  echo "$1  $2.part" | sha256sum -c --quiet -
  mv "$2.part" "$2"; echo "fetched $2"
}

get 78ff51c38496b7fc8b8ebdb6cc8c1abb02fa6c38427c6848254cdaba57fcce7c models/palm_detection_mediapipe_2023feb.onnx $LFS/palm_detection_mediapipe/palm_detection_mediapipe_2023feb.onnx
get db0898ae717b76b075d9bf563af315b29562e11f8df5027a1ef07b02bef6d81c models/handpose_estimation_mediapipe_2023feb.onnx $LFS/handpose_estimation_mediapipe/handpose_estimation_mediapipe_2023feb.onnx
get 552d8a984054e59b5d773d24b9b12022b22046ceb2bbc4c9aaeaceb36a9ddf24 models/human_segmentation_pphumanseg_2023mar.onnx $LFS/human_segmentation_pphumanseg/human_segmentation_pphumanseg_2023mar.onnx
get ecf8ca2611d08fa25948a4fc10710af9120e88243a54da6356bacea17ff3e36e fixtures/images/pointing_up.jpg "$MP/pointing_up.jpg?generation=1782185079090086"
get a6f11efaa834706db23f275b6115058fa87fc7f14362681e6abe14e82749de3e fixtures/images/portrait.jpg "$MP/portrait.jpg?generation=1782185108020964"

# Upstream reference code, used only by tools/reference.py.
mkdir -p fixtures/upstream
for f in palm_detection_mediapipe/mp_palmdet.py handpose_estimation_mediapipe/mp_handpose.py human_segmentation_pphumanseg/pphumanseg.py; do
  curl -fsSL "$RAW/$f" -o "fixtures/upstream/$(basename "$f")"
done
