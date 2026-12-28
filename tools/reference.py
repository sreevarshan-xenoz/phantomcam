"""Development only: runs OpenCV Zoo's own code on the fixtures and records its
outputs, which the Rust tests compare against.

uv run --python 3.12 --with opencv-python-headless,numpy python tools/reference.py
"""
import json, sys
from pathlib import Path
import cv2, numpy as np

root = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(root / "fixtures/upstream"))
from mp_palmdet import MPPalmDet
from mp_handpose import MPHandPose
from pphumanseg import PPHumanSeg

models = root / "models"
out = {"opencv": cv2.__version__}


def load(name):
    return cv2.imread(str(root / f"fixtures/images/{name}.jpg"))


class PalmDet(MPPalmDet):
    """Upstream computes 376 * (192 / 376) = 191.99... and truncates it to 191,
    squashing the image by a row. This does the same letterbox without the error."""

    def _preprocess(self, image):
        h, w = image.shape[:2]
        side = max(h, w)
        rh, rw = h * 192 // side, w * 192 // side
        top, left = (192 - rh) // 2, (192 - rw) // 2
        square = np.zeros((192, 192, 3), np.uint8)
        square[top:top + rh, left:left + rw] = cv2.resize(image, (rw, rh))
        blob = cv2.cvtColor(square, cv2.COLOR_BGR2RGB).astype(np.float32)[None] / 255
        return blob, np.array([left, top]) * side / 192


hand = load("pointing_up")
palm_net = PalmDet(str(models / "palm_detection_mediapipe_2023feb.onnx"), 0.3, 0.6)
i = np.arange(0, 2016)
anchors = np.concatenate([
    np.array([[(x + .5) / n, (y + .5) / n] for y in range(n) for x in range(n) for _ in range(k)])
    for n, k in ((24, 2), (12, 6))])
assert anchors.shape == palm_net.anchors.shape and np.abs(anchors - palm_net.anchors).max() < 1e-5
palms = palm_net.infer(hand)
out["palm"] = palms.tolist()
pose = MPHandPose(str(models / "handpose_estimation_mediapipe_2023feb.onnx"), 0.8).infer(hand, palms[0])
out["hand_landmarks"] = pose[4:67].reshape(21, 3)[:, :2].tolist()
out["handedness"], out["hand_confidence"] = float(pose[130]), float(pose[131])

person = load("portrait")
seg = PPHumanSeg(str(models / "human_segmentation_pphumanseg_2023mar.onnx"))
seg._currentInputSize = person.shape
seg._model.setInput(seg._preprocess(person))
raw = seg._model.forward()[0]
print("seg", raw.shape, "channel sum", raw.sum(0).min(), raw.sum(0).max(), "fg frac", (raw[1] > raw[0]).mean())
out["seg_grid"] = raw[1, 4::8, 4::8].tolist()
out["seg_foreground_fraction"] = float((raw[1] > raw[0]).mean())
(root / "fixtures/reference/opencv_zoo.json").write_text(json.dumps(out))
print("hand img", hand.shape, "person img", person.shape, "palms", len(palms), "conf", pose[131], "handedness", pose[130])
