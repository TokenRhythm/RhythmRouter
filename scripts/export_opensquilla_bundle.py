#!/usr/bin/env python3
"""Export OpenSquilla's frozen preprocessing `.joblib` artifacts into a compact
pure-Rust binary bundle (`opensquilla_preprocess.bin`) and stage the authorized
`router-bert60-int8-intent-lightgbm-tier-v1` model assets for RhythmRouter.

Runtime `rhythm.exe` has zero Python/pickle/joblib dependency.
"""

from __future__ import annotations

import hashlib
import pathlib
import pickle
import shutil
import struct
import urllib.request
import zipfile
import numpy as np


MAGIC = b"OSQPV001"
ORT_NUGET_VERSION = "1.20.1"


class _DummyObj:
    def __init__(self, *args: object, **kwargs: object) -> None:
        pass

    def __setstate__(self, state: object) -> None:
        if isinstance(state, dict):
            self.__dict__.update(state)
        else:
            self._state = state


class _NumpyArrayWrapper(_DummyObj):
    shape: tuple[int, ...]
    order: str
    dtype: np.dtype

    def read_array(self, fh: object) -> np.ndarray:
        align = getattr(self, "numpy_array_alignment_bytes", None)
        if align is not None:
            pad_len = fh.read(1)[0]  # type: ignore[attr-defined]
            fh.read(pad_len)  # type: ignore[attr-defined]
        count = int(np.prod(self.shape))
        raw = fh.read(count * self.dtype.itemsize)  # type: ignore[attr-defined]
        return np.frombuffer(raw, dtype=self.dtype).reshape(self.shape, order=self.order).copy()


class _JoblibUnpickler(pickle._Unpickler):  # type: ignore[attr-defined]
    def __init__(self, fh: object) -> None:
        super().__init__(fh)  # type: ignore[arg-type]
        self._raw_fh = fh

    def find_class(self, module: str, name: str) -> object:
        if name == "NumpyArrayWrapper":
            return _NumpyArrayWrapper
        try:
            return super().find_class(module, name)
        except Exception:
            return type(name, (_DummyObj,), {"__module__": module})

    def load_build(self) -> None:
        super().load_build()
        if isinstance(self.stack[-1], _NumpyArrayWrapper):
            self.stack[-1] = self.stack[-1].read_array(self._raw_fh)


_JoblibUnpickler.dispatch = pickle._Unpickler.dispatch.copy()  # type: ignore[attr-defined]
_JoblibUnpickler.dispatch[pickle.BUILD[0]] = _JoblibUnpickler.load_build


def load_joblib(path: pathlib.Path) -> object:
    with path.open("rb") as fh:
        return _JoblibUnpickler(fh).load()


def export_preprocess_bin(assets_root: pathlib.Path, out_path: pathlib.Path) -> None:
    scaler = load_joblib(assets_root / "intent/standard_scaler88.joblib")
    pca_wrap = load_joblib(assets_root / "preprocess/feature/artifacts/pca64.joblib")
    tfidf_wrap = load_joblib(assets_root / "preprocess/feature/artifacts/tfidf_char_wb_2_4.joblib")
    svd_wrap = load_joblib(assets_root / "preprocess/feature/artifacts/svd100.joblib")

    pca = getattr(pca_wrap, "estimator", pca_wrap)
    tfidf = getattr(tfidf_wrap, "estimator", tfidf_wrap)
    svd = getattr(svd_wrap, "estimator", svd_wrap)

    scaler_mean = np.asarray(scaler.mean_, dtype="<f4")  # type: ignore[attr-defined]
    scaler_scale = np.asarray(scaler.scale_, dtype="<f4")  # type: ignore[attr-defined]
    pca_mean = np.asarray(pca.mean_, dtype="<f4")
    pca_comp = np.asarray(pca.components_, dtype="<f4", order="C")
    tfidf_idf = np.asarray(tfidf._tfidf.idf_, dtype="<f4")
    # Store [10000, 100] C-contiguous so each column `c` is a contiguous 100-float row!
    svd_col_rows = np.ascontiguousarray(np.asarray(svd.components_, dtype="<f4").T, dtype="<f4")
    vocab: dict[str, int] = tfidf.vocabulary_

    assert scaler_mean.shape == (88,)
    assert scaler_scale.shape == (88,)
    assert pca_mean.shape == (512,)
    assert pca_comp.shape == (64, 512)
    assert tfidf_idf.shape == (10000,)
    assert svd_col_rows.shape == (10000, 100)
    assert len(vocab) == 10000

    out_path.parent.mkdir(parents=True, exist_ok=True)
    with out_path.open("wb") as out:
        out.write(MAGIC)
        out.write(scaler_mean.tobytes(order="C"))
        out.write(scaler_scale.tobytes(order="C"))
        out.write(pca_mean.tobytes(order="C"))
        out.write(pca_comp.tobytes(order="C"))
        out.write(tfidf_idf.tobytes(order="C"))
        out.write(svd_col_rows.tobytes(order="C"))
        out.write(struct.pack("<I", len(vocab)))
        for ngram, col_idx in sorted(vocab.items(), key=lambda kv: int(kv[1])):
            raw_ng = ngram.encode("utf-8")
            out.write(struct.pack("<HI", len(raw_ng), int(col_idx)))
            out.write(raw_ng)

    digest = hashlib.sha256(out_path.read_bytes()).hexdigest()
    print(f"Wrote {out_path} ({out_path.stat().st_size} bytes, sha256={digest})")


def stage_opensquilla_bundle(repo_root: pathlib.Path) -> None:
    sq_root = repo_root / "refs/opensquilla/src/opensquilla/squilla_router"
    assets_root = sq_root / "lightgbm_model/assets"
    bge_root = sq_root / "models/v4.2_phase3_inference/bge_onnx"

    pre_asset = repo_root / "assets/opensquilla/opensquilla_preprocess.bin"
    export_preprocess_bin(assets_root, pre_asset)

    dest = repo_root / "assets/models/opensquilla"
    (dest / "bge").mkdir(parents=True, exist_ok=True)
    (dest / "intent").mkdir(parents=True, exist_ok=True)
    (dest / "tier").mkdir(parents=True, exist_ok=True)
    (dest / "preprocess").mkdir(parents=True, exist_ok=True)

    copies = [
        (assets_root / "model_manifest.json", dest / "model_manifest.json"),
        (bge_root / "model.onnx", dest / "bge/model.onnx"),
        (bge_root / "tokenizer.json", dest / "bge/tokenizer.json"),
        (assets_root / "intent/model.int8.onnx", dest / "intent/model.int8.onnx"),
        (assets_root / "intent/calibration.json", dest / "intent/calibration.json"),
        (assets_root / "tier/model.txt.gz", dest / "tier/model.txt.gz"),
        (assets_root / "tier/calibration.json", dest / "tier/calibration.json"),
        (pre_asset, dest / "preprocess/opensquilla_preprocess.bin"),
    ]
    for src, dst in copies:
        if not dst.exists() or dst.stat().st_size != src.stat().st_size:
            shutil.copy2(src, dst)
            print(f"Staged {dst.relative_to(repo_root)} ({dst.stat().st_size} bytes)")

    rt_dll = repo_root / "assets/models/runtime/onnxruntime.dll"
    if not rt_dll.exists() or rt_dll.stat().st_size == 0:
        rt_dll.parent.mkdir(parents=True, exist_ok=True)
        url = f"https://www.nuget.org/api/v2/package/Microsoft.ML.OnnxRuntime/{ORT_NUGET_VERSION}"
        nupkg = rt_dll.parent / "onnxruntime.nupkg.part"
        print(f"Downloading {url} ...")
        req = urllib.request.Request(url, headers={"User-Agent": "RhythmRouter/0.1"})
        with urllib.request.urlopen(req, timeout=120) as resp, nupkg.open("wb") as fh:
            shutil.copyfileobj(resp, fh)
        with zipfile.ZipFile(nupkg) as zf:
            data = zf.read("runtimes/win-x64/native/onnxruntime.dll")
            rt_dll.write_bytes(data)
        nupkg.unlink(missing_ok=True)
        print(f"Staged {rt_dll.relative_to(repo_root)} ({rt_dll.stat().st_size} bytes)")


if __name__ == "__main__":
    stage_opensquilla_bundle(pathlib.Path(__file__).resolve().parent.parent)
