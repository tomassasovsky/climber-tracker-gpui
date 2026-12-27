#!/bin/sh
# Downloads the YOLO26 pose model and exports it as ONNX, into ./models.
# Needs Python 3.12. The model is AGPL-3.0: https://ultralytics.com/license
set -e
cd "$(dirname "$0")/.."
NAME="yolo26s-pose"
mkdir -p models/work
PYTHON=${PYTHON:-python3.12}
if ! command -v "$PYTHON" >/dev/null; then
  PYTHON=python3
fi
[ -d models/work/venv ] || "$PYTHON" -m venv models/work/venv
models/work/venv/bin/pip install --quiet "ultralytics==8.4.239"
cd models/work
venv/bin/yolo export model="$NAME.pt" format=onnx imgsz=1280,960
mv "$NAME.onnx" ..
echo "Ready: models/$NAME.onnx"
