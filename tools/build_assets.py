from __future__ import annotations

import json
import re
import shutil
from pathlib import Path

import cv2
import numpy as np
from PIL import Image
from psd_tools import PSDImage

ROOT = Path(__file__).resolve().parents[1]
ASSETS = ROOT / "assets"
BUILD = ASSETS / "build"
MANIFEST = ASSETS / "manifest"
COMPARE = ROOT / "assets_compare"

WINDOWS = {
    "main": {
        "psd": ASSETS / "sprites/main_window/main_window.psd",
        "skin": ASSETS / "skin/main_window.png",
        "sprite_dir": ASSETS / "sprites/main_window",
        "base_size": [752.0, 325.0],
    },
    "equalizer": {
        "psd": ASSETS / "sprites/equalizer/equalizer.psd",
        "skin": ASSETS / "skin/equalizer.png",
        "sprite_dir": ASSETS / "sprites/equalizer",
        "base_size": [746.75, 245.75],
    },
    "playlist": {
        "psd": ASSETS / "sprites/playlist/playlist.psd",
        "skin": ASSETS / "skin/playlist.png",
        "sprite_dir": ASSETS / "sprites/playlist",
        "base_size": [649.0, 747.5],
    },
}

SPRITE_DIRS = {
    "main": "build/sprites/main",
    "equalizer": "build/sprites/equalizer",
    "playlist": "build/sprites/playlist",
}
LAYER_DIRS = {
    "main": "build/layers/main",
    "equalizer": "build/layers/equalizer",
    "playlist": "build/layers/playlist",
}
BG_DIR = "build/backgrounds"
DERIVED_DIR = "build/derived"

BUTTON_NAMES = {
    "setting",
    "main_btn_close",
    "main_btn_minimize",
    "main_btn_eq",
    "main_btn_playlist",
    "main_btn_prev",
    "main_btn_pause",
    "main_btn_stop",
    "main_btn_next",
    "main_btn_eject",
    "eq_btn_on",
    "eq_btn_auto",
    "eq_btn_presets",
    "eq_btn_close",
    "eq_btn_minimize",
    "pl_btn_close",
    "pl_btn_minimize",
    "pl_btn_shade",
    "pl_btn_add",
    "pl_btn_rem",
    "pl_btn_sel",
    "pl_btn_misc",
    "pl_btn_listopts",
    "pl_btn_mini_prev",
    "pl_btn_mini_play",
    "pl_btn_mini_pause",
    "pl_btn_mini_stop",
    "pl_btn_mini_next",
}

TOGGLE_NAMES = {
    "main_btn_shuffle",
    "main_btn_repeat",
}

SLIDER_GROUPS = {
    "main_posbar_track": "seek_track",
    "main_posbar_thumb": "seek_thumb",
    "main_slider_volume_track": "volume_track",
    "main_slider_volume_thumb": "volume_thumb",
    "main_slider_balance_track": "balance_track",
    "main_slider_balance_thumb": "balance_thumb",
    "eq_preamp_track": "eq_preamp_track",
    "eq_preamp_knob": "eq_preamp_knob",
    "eq_slider_track": "eq_band_track",
    "eq_slider_knob": "eq_band_knob",
}

SPECIAL_ROLES = {
    "vu_dial": "vu_dial",
    "vu_needle": "vu_needle",
    "vu_mechanism": "vu_mechanism",
    "pl_row_selected": "selected_row",
    "pl_scroll_thumb": "scroll_thumb",
    "pl_time_panel": "time_panel",
    "pl_title_logo": "title_panel",
    "main_spec_cell_lit": "spectrum_cell",
    "ticker_dot_on": "ticker_dot",
    "main_ind_play": "indicator_play",
    "main_ind_pause": "indicator_pause",
    "main_mono": "channel_mono",
    "main_stereo": "channel_stereo",
    "audio_format_title": "format_panel",
}


def safe_name(value):
    value = re.sub(r"[^0-9A-Za-z_.-]+", "_", value)
    return value.strip("_") or "layer"


def rel(path):
    return path.relative_to(ASSETS).as_posix()


def logical_rect(rect):
    x, y, w, h = rect
    return [x / 4.0, y / 4.0, w / 4.0, h / 4.0]


def add_sprite(sprites, sid, path, window, rect, state="normal", source="psd", derived=False, note=""):
    if sid in sprites:
        raise ValueError(f"duplicate sprite id: {sid}")
    sprites[sid] = {
        "file": rel(path),
        "window": window,
        "state": state,
        "source": source,
        "source_rect": [int(v) for v in rect],
        "logical_rect": logical_rect(rect),
        "derived": bool(derived),
        "note": note,
    }


def extract_layer(layer, composite):
    left, top, right, bottom = (int(v) for v in layer.bbox)
    width, height = max(0, right - left), max(0, bottom - top)
    if width == 0 or height == 0:
        return None
    image = None
    try:
        image = layer.topil()
    except Exception:
        image = None
    if image is None:
        image = composite.crop((left, top, right, bottom)).convert("RGBA")
    else:
        image = image.convert("RGBA")
        if image.size != (width, height):
            fixed = Image.new("RGBA", (width, height), (0, 0, 0, 0))
            fixed.paste(image, (0, 0))
            image = fixed
    array = np.array(image)
    if array.ndim == 2:
        array = np.dstack([array, np.full(array.shape, 255, np.uint8)])
    if array.shape[2] == 3:
        array = np.dstack([array, np.full(array.shape[:2], 255, np.uint8)])
    return Image.fromarray(array)


def find_existing(window):
    source = WINDOWS[window]["sprite_dir"]
    found = {}
    for path in sorted(source.glob("*.png")):
        if path.stem.endswith("_background"):
            continue
        with Image.open(path) as image:
            size = image.size
        found[path.stem] = (path, size)
    return found


def copy_existing(window, sprites):
    target = ROOT / ASSETS / SPRITE_DIRS[window]
    target.mkdir(parents=True, exist_ok=True)
    copied = {}
    for stem, (source, size) in find_existing(window).items():
        path = target / f"{stem}.png"
        shutil.copyfile(source, path)
        sid = f"sprite.{window}.{stem}"
        add_sprite(
            sprites,
            sid,
            path,
            window,
            [0, 0, size[0], size[1]],
            state="source",
            source="existing",
            note=f"existing {rel(source)}",
        )
        copied[stem] = {"id": sid, "path": path, "size": size}
    return copied


def load_sprite_image(sprites, sid):
    path = ASSETS / sprites[sid]["file"]
    return Image.open(path).convert("RGBA")


def derive_state(sprites, window, base_sid, state, brightness=1.0, dx=0, dy=0, note=""):
    base = load_sprite_image(sprites, base_sid)
    array = np.array(base)
    if dy or dx:
        shifted = np.zeros_like(array)
        if dy > 0:
            shifted[dy:] = array[:-dy]
        elif dy < 0:
            shifted[:dy] = array[-dy:]
        else:
            shifted[:] = array
        array = shifted
        if dx > 0:
            array[:, dx:] = array[:, :-dx]
        elif dx < 0:
            array[:, :dx] = array[:, -dx:]
    rgb = np.clip(array[..., :3].astype(np.float32) * brightness, 0, 255).astype(np.uint8)
    array = np.dstack([rgb, array[..., 3]])
    stem = base_sid.replace(".", "_")
    path = ROOT / ASSETS / DERIVED_DIR / window / f"{stem}_{state}.png"
    path.parent.mkdir(parents=True, exist_ok=True)
    Image.fromarray(array).save(path, optimize=True)
    sid = f"derived.{window}.{stem}.{state}"
    h, w = array.shape[:2]
    add_sprite(
        sprites,
        sid,
        path,
        window,
        [0, 0, w, h],
        state=state,
        source="derived",
        derived=True,
        note=note or f"derived from {base_sid}",
    )
    return sid


def pick_state(sprites, window, base_sid, base_stem, state):
    existing = f"sprite.{window}.{base_stem}_{state}"
    if existing in sprites:
        return existing
    if state == "hover":
        return derive_state(sprites, window, base_sid, state, brightness=1.08, note="hover derived")
    if state == "pressed":
        return derive_state(sprites, window, base_sid, state, brightness=0.92, dy=2, note="pressed derived")
    if state == "off":
        return derive_state(sprites, window, base_sid, state, brightness=0.45, note="off derived")
    return base_sid


def layer_sprite_id(window, index):
    return f"layer.{window}.{index:02d}"


def make_states(sprites, window, element_id, base_sid, base_stem, sample_state, toggle=False):
    states = {}
    if toggle:
        states["off"] = {"sprite": base_sid}
        states["on"] = {"sprite": pick_state(sprites, window, base_sid, base_stem, "on")}
        states["hover"] = {"sprite": pick_state(sprites, window, base_sid, base_stem, "hover")}
        states["pressed"] = {"sprite": pick_state(sprites, window, base_sid, base_stem, "pressed")}
        if states["on"]["sprite"] == base_sid:
            states["on"]["sprite"] = pick_state(sprites, window, base_sid, base_stem, "pressed")
    else:
        states["normal"] = {"sprite": base_sid}
        states["hover"] = {"sprite": pick_state(sprites, window, base_sid, base_stem, "hover")}
        states["pressed"] = {"sprite": pick_state(sprites, window, base_sid, base_stem, "pressed")}
    if sample_state not in states:
        sample_state = next(iter(states))
    return states, sample_state


def element(window, eid, etype, role, group, rect, z, sample_sprite, sample_visible=True, **extra):
    data = {
        "id": eid,
        "window": window,
        "type": etype,
        "role": role,
        "group": group,
        "rect": [int(v) for v in rect],
        "z": z,
        "sample_sprite": sample_sprite,
        "sample_visible": bool(sample_visible),
    }
    data.update(extra)
    return data


def build_window(window, sprites):
    cfg = WINDOWS[window]
    psd = PSDImage.open(cfg["psd"])
    composite = psd.composite(force=True).convert("RGB")
    reference = COMPARE / "reference" / f"{window}.png"
    reference.parent.mkdir(parents=True, exist_ok=True)
    composite.save(reference)

    layers = list(psd)
    background = layers[0].topil().convert("RGB")
    bg_path = ROOT / ASSETS / BG_DIR / f"{window}.png"
    bg_path.parent.mkdir(parents=True, exist_ok=True)
    background.save(bg_path)
    bg_sid = f"background.{window}"
    width, height = background.size
    add_sprite(
        sprites,
        bg_sid,
        bg_path,
        window,
        [0, 0, width, height],
        state="background",
        source="psd",
        note=f"{layers[0].name} layer",
    )

    target = ROOT / ASSETS / LAYER_DIRS[window]
    target.mkdir(parents=True, exist_ok=True)

    raw = []
    for index, layer in enumerate(layers[1:], start=1):
        if layer.is_group():
            continue
        rect = tuple(int(v) for v in layer.bbox)
        if rect[2] <= rect[0] or rect[3] <= rect[1]:
            continue
        image = extract_layer(layer, composite)
        if image is None:
            continue
        name = layer.name or f"layer_{index}"
        path = target / f"{index:02d}_{safe_name(name)}.png"
        image.save(path, optimize=True)
        sid = layer_sprite_id(window, index)
        add_sprite(
            sprites,
            sid,
            path,
            window,
            [rect[0], rect[1], image.size[0], image.size[1]],
            state="normal",
            source="psd",
            note=f"PSD layer {index}: {name}",
        )
        raw.append(
            {
                "index": index,
                "name": name,
                "sprite": sid,
                "rect": [rect[0], rect[1], image.size[0], image.size[1]],
                "z": index,
            }
        )

    return {
        "psd": str(cfg["psd"]),
        "skin": str(cfg["skin"]),
        "size": [width, height],
        "background": bg_sid,
        "reference": str(reference),
        "raw": raw,
        "composite": composite,
        "background_image": background,
    }


def nearest_knob(tracks, knobs):
    pairs = []
    for track in tracks:
        tx, _, tw, _ = track["rect"]
        tc = tx + tw / 2.0
        knob = min(knobs, key=lambda item: abs(item["rect"][0] + item["rect"][2] / 2.0 - tc))
        pairs.append(
            {
                "track": track["element"],
                "knob": knob["element"],
                "track_rect": track["rect"],
                "knob_rect": knob["rect"],
            }
        )
    return pairs


def main():
    for path in (BUILD, MANIFEST, COMPARE / "reference"):
        path.mkdir(parents=True, exist_ok=True)
    sprites = {}
    windows = {}
    raw_layers = {}
    existing = {}

    for window in WINDOWS:
        print(f"[{window}] extracting layers")
        windows[window] = build_window(window, sprites)
        existing[window] = copy_existing(window, sprites)

    result = {
        "schema": "winplayer-slice/1",
        "design_scale": 4,
        "windows": {},
        "sprites": sprites,
    }
    skin = {
        "schema": "winplayer-skin/1",
        "design_scale": 4,
        "windows": {},
        "backgrounds": {},
        "elements": [],
        "groups": {},
        "layers": [],
        "sample": {},
    }

    for window, data in windows.items():
        width, height = data["size"]
        result["windows"][window] = {
            "design_size": [width, height],
            "base_size": WINDOWS[window]["base_size"],
            "psd": data["psd"],
            "skin": data["skin"],
        }
        skin["windows"][window] = {
            "design_size": [width, height],
            "base_size": WINDOWS[window]["base_size"],
            "scale_range": [0.5, 3.0],
            "background": data["background"],
            "resizable": True,
        }
        skin["backgrounds"][window] = data["background"]
        for rec in data["raw"]:
            skin["layers"].append(
                {
                    "window": window,
                    "name": rec["name"],
                    "sprite": rec["sprite"],
                    "rect": rec["rect"],
                    "z": rec["z"],
                }
            )

    elements = skin["elements"]

    main_raw = windows["main"]["raw"]
    main_tracks = {}
    main_thumbs = {}

    time_cells = []
    for rec in main_raw:
        if not rec["name"].startswith("main_digit_"):
            continue
        digit = rec["name"].rsplit("_", 1)[-1]
        source_stem = f"main_digit_{digit}"
        sid = f"sprite.main.{source_stem}"
        if sid not in sprites:
            sid = rec["sprite"]
        rect = rec["rect"]
        if sid in sprites:
            rect = [rect[0], rect[1], sprites[sid]["source_rect"][2], sprites[sid]["source_rect"][3]]
        eid = f"main.time.{len(time_cells)}"
        elements.append(
            element(
                "main", eid, "digit", "time_digit", "time", rect, rec["z"], sid,
                sample_visible=True, sample_digit=digit,
            )
        )
        time_cells.append({"id": eid, "rect": rect, "sprite": sid, "digit": digit, "z": rec["z"]})

    bitrate_cells = []
    for rec in main_raw:
        if not rec["name"].startswith("kbps_digit_"):
            continue
        digit = rec["name"].rsplit("_", 1)[-1]
        sid = f"sprite.main.kbps_digit_{digit}"
        if sid not in sprites:
            sid = rec["sprite"]
        rect = rec["rect"]
        if sid in sprites:
            rect = [rect[0], rect[1], sprites[sid]["source_rect"][2], sprites[sid]["source_rect"][3]]
        eid = f"main.bitrate.{len(bitrate_cells)}"
        elements.append(
            element(
                "main", eid, "digit", "bitrate_digit", "bitrate", rect, rec["z"], sid,
                sample_visible=True, sample_digit=digit,
            )
        )
        bitrate_cells.append({"id": eid, "rect": rect, "sprite": sid, "digit": digit, "z": rec["z"]})

    time_cells.sort(key=lambda cell: cell["rect"][0])
    bitrate_cells.sort(key=lambda cell: cell["rect"][0])
    samplerate_cells = []
    for rec in main_raw:
        if not rec["name"].startswith("kHz_digit_"):
            continue
        digit = rec["name"].rsplit("_", 1)[-1]
        sid = f"sprite.main.kHz_digit_{digit}"
        if sid not in sprites:
            sid = rec["sprite"]
        rect = rec["rect"]
        if sid in sprites:
            rect = [rect[0], rect[1], sprites[sid]["source_rect"][2], sprites[sid]["source_rect"][3]]
        eid = f"main.samplerate.{len(samplerate_cells)}"
        elements.append(
            element(
                "main", eid, "digit", "samplerate_digit", "samplerate", rect, rec["z"], sid,
                sample_visible=True, sample_digit=digit,
            )
        )
        samplerate_cells.append({"id": eid, "rect": rect, "sprite": sid, "digit": digit, "z": rec["z"]})
    samplerate_cells.sort(key=lambda cell: cell["rect"][0])

    spectrum_cells = []
    ticker_dots = []
    for rec in main_raw:
        name = rec["name"]
        if name in ("main_digit_1", "main_digit_2", "main_digit_3", "main_digit_4", "main_digit_5"):
            continue
        if name.startswith("kbps_digit_") or name.startswith("kHz_digit_"):
            continue
        if name == "main_spec_cell_lit":
            eid = f"main.spectrum.cell.{len(spectrum_cells)}"
            elements.append(
                element(
                    "main", eid, "spectrum_cell", "spectrum_cell", "spectrum",
                    rec["rect"], rec["z"], rec["sprite"], sample_visible=True,
                )
            )
            spectrum_cells.append({"id": eid, "rect": rec["rect"], "sprite": rec["sprite"], "z": rec["z"]})
            continue
        if name == "ticker_dot_on":
            eid = "main.ticker.sample"
            elements.append(
                element(
                    "main", eid, "ticker_dot", "ticker_dot", "ticker",
                    rec["rect"], rec["z"], rec["sprite"], sample_visible=True,
                )
            )
            ticker_dots.append({"id": eid, "rect": rec["rect"], "sprite": rec["sprite"]})
            continue

        visible = True
        if name == "main_ind_pause":
            visible = False
        if name == "main_mono":
            visible = False

        if name == "main_btn_play_pressed":
            continue
        if name in ("main_btn_shuffle_pressed", "main_btn_repeat_pressed"):
            base_stem = name.replace("_pressed", "")
            base_sid = f"sprite.main.{base_stem}"
            if base_sid not in sprites:
                base_sid = rec["sprite"]
            states, sample_state = make_states(sprites, "main", "", base_sid, base_stem, "on", toggle=True)
            states["on"] = {"sprite": rec["sprite"]}
            eid = f"main.toggle.{base_stem.replace('main_btn_', '')}"
            elements.append(
                element(
                    "main", eid, "toggle", "toggle", "toggles", rec["rect"], rec["z"],
                    states["on"]["sprite"], sample_visible=True,
                    states=states, sample_state="on", name=base_stem,
                )
            )
            continue

        if name in TOGGLE_NAMES:
            continue

        if name in BUTTON_NAMES:
            stem = name
            base_sid = rec["sprite"]
            states, sample_state = make_states(sprites, "main", "", base_sid, stem, "normal")
            eid = f"main.button.{stem}"
            elements.append(
                element(
                    "main", eid, "button", "button", "buttons", rec["rect"], rec["z"],
                    base_sid, sample_visible=True, states=states, sample_state=sample_state, name=stem,
                )
            )
            continue

        if name in SLIDER_GROUPS:
            group = SLIDER_GROUPS[name]
            eid = f"main.slider.{group}.{rec['index']}"
            elements.append(
                element(
                    "main", eid, "slider", group, group, rec["rect"], rec["z"],
                    rec["sprite"], sample_visible=True, name=name,
                )
            )
            if group.endswith("_track"):
                main_tracks[group[:-6]] = {"element": eid, "rect": rec["rect"]}
            elif group.endswith("_thumb"):
                main_thumbs[group[:-6]] = {"element": eid, "rect": rec["rect"]}
            continue

        if name in SPECIAL_ROLES:
            role = SPECIAL_ROLES[name]
            eid = f"main.{role}.{rec['index']}"
            extra = {}
            if name == "audio_format_title":
                extra["sample_text"] = "mp3"
                extra["text_color"] = [255, 143, 24]
                extra["text_rect"] = [rec["rect"][0] + 54, rec["rect"][1] + 8, 150, 75]
            elements.append(
                element(
                    "main", eid, role, role, role, rec["rect"], rec["z"],
                    rec["sprite"], sample_visible=visible, name=name, **extra,
                )
            )
            continue

        eid = f"main.static.{rec['index']}"
        elements.append(
            element(
                "main", eid, "static", "static", "static", rec["rect"], rec["z"],
                rec["sprite"], sample_visible=visible, name=name,
            )
        )

    play_rect = [459, 1025, 298, 151]
    play_sid = "sprite.main.main_btn_play"
    if play_sid in sprites:
        states, _ = make_states(sprites, "main", "", play_sid, "main_btn_play", "normal")
        elements.append(
            element(
                "main", "main.button.main_btn_play", "button", "button", "buttons",
                play_rect, 40.5, states["hover"]["sprite"], sample_visible=True,
                states=states, sample_state="hover", name="main_btn_play",
            )
        )

    eq_raw = windows["equalizer"]["raw"]
    eq_tracks = []
    eq_knobs = []
    eq_preamp_track = None
    eq_preamp_knob = None
    for rec in eq_raw:
        name = rec["name"]
        if name in BUTTON_NAMES:
            base_sid = rec["sprite"]
            states, sample_state = make_states(sprites, "equalizer", "", base_sid, name, "normal")
            eid = f"equalizer.button.{name}"
            elements.append(
                element(
                    "equalizer", eid, "button", "button", "buttons", rec["rect"], rec["z"],
                    base_sid, sample_visible=True, states=states, sample_state=sample_state, name=name,
                )
            )
            continue
        if name in SLIDER_GROUPS:
            eid = f"equalizer.slider.{SLIDER_GROUPS[name]}.{rec['index']}"
            elements.append(
                element(
                    "equalizer", eid, "slider", SLIDER_GROUPS[name], SLIDER_GROUPS[name],
                    rec["rect"], rec["z"], rec["sprite"], sample_visible=True, name=name,
                )
            )
            if name == "eq_slider_track":
                eq_tracks.append({"element": eid, "rect": rec["rect"]})
            elif name == "eq_slider_knob":
                eq_knobs.append({"element": eid, "rect": rec["rect"]})
            elif name == "eq_preamp_track":
                eq_preamp_track = {"element": eid, "rect": rec["rect"]}
            elif name == "eq_preamp_knob":
                eq_preamp_knob = {"element": eid, "rect": rec["rect"]}
            continue
        eid = f"equalizer.static.{rec['index']}"
        elements.append(
            element(
                "equalizer", eid, "static", "static", "static", rec["rect"], rec["z"],
                rec["sprite"], sample_visible=True, name=name,
            )
        )

    playlist_raw = windows["playlist"]["raw"]
    for rec in playlist_raw:
        name = rec["name"]
        if name in BUTTON_NAMES:
            base_sid = rec["sprite"]
            states, sample_state = make_states(sprites, "playlist", "", base_sid, name, "normal")
            eid = f"playlist.button.{name}"
            elements.append(
                element(
                    "playlist", eid, "button", "button", "buttons", rec["rect"], rec["z"],
                    base_sid, sample_visible=True, states=states, sample_state=sample_state, name=name,
                )
            )
            continue
        if name in SPECIAL_ROLES:
            role = SPECIAL_ROLES[name]
            eid = f"playlist.{role}.{rec['index']}"
            elements.append(
                element(
                    "playlist", eid, role, role, role, rec["rect"], rec["z"],
                    rec["sprite"], sample_visible=True, name=name,
                )
            )
            continue
        eid = f"playlist.static.{rec['index']}"
        elements.append(
            element(
                "playlist", eid, "static", "static", "static", rec["rect"], rec["z"],
                rec["sprite"], sample_visible=True, name=name,
            )
        )

    eq_pairs = nearest_knob(eq_tracks, eq_knobs)
    for pair in eq_pairs:
        pair["orientation"] = "vertical"
        pair["kind"] = "eq_band"
    main_sliders = {}
    for kind in ("volume", "balance", "seek"):
        track = main_tracks.get(kind)
        thumb = main_thumbs.get(kind)
        if track and thumb:
            main_sliders[kind] = {
                "track": track["element"],
                "thumb": thumb["element"],
                "orientation": "horizontal",
                "track_rect": track["rect"],
                "thumb_rect": thumb["rect"],
            }
    preamp = None
    if eq_preamp_track and eq_preamp_knob:
        preamp = {
            "track": eq_preamp_track["element"],
            "knob": eq_preamp_knob["element"],
            "orientation": "vertical",
            "kind": "eq_preamp",
            "track_rect": eq_preamp_track["rect"],
            "knob_rect": eq_preamp_knob["rect"],
        }
    spectrum_origin = [138, 603]
    skin["groups"] = {
        "main": {
            "sliders": main_sliders,
            "time": {"format": "H:MM:SS", "cells": time_cells},
            "bitrate": {"cells": bitrate_cells},
            "samplerate": {"cells": samplerate_cells},
            "spectrum": {
                "cols": 10,
                "rows": 7,
                "origin": spectrum_origin,
                "cell_size": [57, 16],
                "pitch": [76, 25],
                "sprite_lit": "sprite.main.main_spec_cell_lit",
                "baseline_always_lit": True,
                "sample_cells": spectrum_cells,
            },
            "ticker": {
                "origin": [988, 235],
                "rows": 7,
                "dot_size": [5, 7],
                "dot_pitch": [8, 10],
                "dot_on": "sprite.main.ticker_dot_on",
                "scroll_cols_per_sec": 12,
                "gap_cols": 12,
                "sample_dots": ticker_dots,
            },
            "vu": {
                "dial": "vu_dial",
                "needle": "vu_needle",
                "mechanism": "vu_mechanism",
                "pivot": [2486.6, 694.0],
                "db_range": [-20, 5],
                "angle_range": [-45, 45],
                "ballistics_ms": 300,
            },
        },
        "equalizer": {"preamp": preamp, "bands": eq_pairs},
    }
    skin["sample"] = {
        "main": {
            "time": "1:23:45",
            "bitrate": "320",
            "samplerate": "44",
            "format": "mp3",
            "channel": "stereo",
            "transport": "play",
            "shuffle": "on",
            "repeat": "on",
        }
    }

    manifest_path = MANIFEST / "slice_manifest.json"
    skin_path = MANIFEST / "skin.json"
    manifest_path.write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")
    skin_path.write_text(json.dumps(skin, ensure_ascii=False, indent=2), encoding="utf-8")

    print(f"wrote {manifest_path} ({len(sprites)} sprites)")
    print(f"wrote {skin_path} ({len(elements)} elements)")

    report = []
    report.append("# Asset build report")
    report.append("")
    report.append(f"Design scale: 4. Sprites: {len(sprites)}. Elements: {len(elements)}.")
    report.append("")
    report.append("## Windows")
    report.append("")
    report.append("| Window | PSD size | Skin | Layers | Background |")
    report.append("|---|---:|---|---:|---|")
    for window, data in windows.items():
        report.append(
            f"| {window} | {data['size'][0]}x{data['size'][1]} | "
            f"`{Path(data['skin']).name}` | {len(data['raw'])} | "
            f"`{sprites[data['background']]['file']}` |"
        )
    report.append("")
    report.append("## Warnings")
    report.append("")
    stale = ASSETS / "sprites/playlist/playlist_background.png"
    if stale.exists():
        with Image.open(stale) as image:
            report.append(
                f"- `playlist_background.png` is {image.size[0]}x{image.size[1]}; "
                "the current playlist mock-up is 2596x2990. The generated background is used instead."
            )
    title = ASSETS / "sprites/main_window/main_scrolling_track_title.png"
    if title.exists():
        report.append(
            "- `main_scrolling_track_title.png` has no PSD layer and did not match the mock-up; "
            "it is not used in the sample composition."
        )
    for window in windows:
        for rec in windows[window]["raw"]:
            if rec["name"] in ("main_btn_play_pressed", "main_btn_shuffle_pressed", "main_btn_repeat_pressed"):
                report.append(
                    f"- `{rec['name']}` is a lit/sample state, not the normal state; "
                    "the semantic state map overrides it."
                )
    report.append("")
    report.append("## Derived states")
    report.append("")
    derived = [sid for sid, info in sprites.items() if info["derived"]]
    if derived:
        for sid in sorted(derived):
            report.append(f"- `{sid}`")
    else:
        report.append("- none")
    report.append("")
    report.append("## State audit")
    report.append("")
    report.append("| Element | States | Sample |")
    report.append("|---|---|---|")
    for el in elements:
        if el.get("states"):
            states = ", ".join(sorted(el["states"]))
            report.append(f"| `{el['id']}` | {states} | `{el.get('sample_state')}` |")
    report.append("")
    report.append("## Notes")
    report.append("")
    report.append("- Raw PSD layers are composited in `z` order for exact PSD reconstruction.")
    report.append("- Fully opaque layers use the raw PSD layer, not the composite crop; slider rails stay clean and do not bake the thumb.")
    report.append("- The skin sample is `1:23:45`, `320 kbps`, `44 kHz`, `mp3`, `stereo`.")
    report.append("- `main_ind_pause` and `main_mono` are hidden in the sample; their off states are in the background.")
    report.append("- `mp3` is drawn by `check.py` with a system font; its panel is masked in SSIM.")
    report.append("- VU pivot is provisional `2486.6,694.0`; confirm after the first visual sample.")
    report.append("")
    (COMPARE / "ASSET_REPORT.md").write_text("\n".join(report), encoding="utf-8")
    print(f"wrote {COMPARE / 'ASSET_REPORT.md'}")


if __name__ == "__main__":
    main()
