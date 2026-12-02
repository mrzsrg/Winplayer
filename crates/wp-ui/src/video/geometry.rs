//! Геометрия элементов управления, попадания курсора и перетаскивание.

use super::controls::VideoControls;
use super::*;

impl VideoControls {
    pub(crate) fn strip_top(&self) -> f32 {
        VIDEO_CONTROLS_STRIP_TOP / VIDEO_CONTROLS_DESIGN[1] * self.size.height as f32
    }

    pub(crate) fn strip_height(&self) -> u32 {
        strip_height_for(self.size)
    }

    pub(crate) fn scale(&self) -> f32 {
        self.size.height as f32 / VIDEO_CONTROLS_DESIGN[1]
    }

    pub(crate) fn track_rect(&self) -> [f32; 4] {
        let sx = self.size.width as f32 / VIDEO_CONTROLS_DESIGN[0];
        let sy = self.size.height as f32 / VIDEO_CONTROLS_DESIGN[1];
        scale_rect(VIDEO_CONTROLS_TRACK, sx, sy)
    }

    pub(crate) fn play_rect(&self) -> [f32; 4] {
        let s = self.scale();
        let sy = self.size.height as f32 / VIDEO_CONTROLS_DESIGN[1];
        let width = VIDEO_CONTROLS_PLAY[2] * s;
        let height = VIDEO_CONTROLS_PLAY[3] * s;
        [
            self.size.width as f32 * 0.5 - width * 0.5,
            (VIDEO_CONTROLS_PLAY[1] + VIDEO_CONTROLS_PLAY[3] * 0.5) * sy - height * 0.5,
            width,
            height,
        ]
    }

    /// Кнопка слева/справа от play/pause: центр откладывается от центра
    /// play-кнопки в дизайн-единицах, поэтому группа всегда остаётся
    /// симметричной, даже если окно шире дизайн-канвы.
    pub(crate) fn side_button_rect(&self, spec: [f32; 4]) -> [f32; 4] {
        let s = self.scale();
        let play = self.play_rect();
        let design_play_cx = VIDEO_CONTROLS_PLAY[0] + VIDEO_CONTROLS_PLAY[2] * 0.5;
        let design_play_cy = VIDEO_CONTROLS_PLAY[1] + VIDEO_CONTROLS_PLAY[3] * 0.5;
        let design_cx = spec[0] + spec[2] * 0.5;
        let design_cy = spec[1] + spec[3] * 0.5;
        let width = spec[2] * s;
        let height = spec[3] * s;
        [
            play[0] + play[2] * 0.5 + (design_cx - design_play_cx) * s - width * 0.5,
            play[1] + play[3] * 0.5 + (design_cy - design_play_cy) * s - height * 0.5,
            width,
            height,
        ]
    }

    pub(crate) fn prev_rect(&self) -> [f32; 4] {
        self.side_button_rect(VIDEO_CONTROLS_PREV)
    }

    pub(crate) fn next_rect(&self) -> [f32; 4] {
        self.side_button_rect(VIDEO_CONTROLS_NEXT)
    }

    pub(crate) fn volume_track_rect(&self) -> [f32; 4] {
        let sx = self.size.width as f32 / VIDEO_CONTROLS_DESIGN[0];
        let sy = self.size.height as f32 / VIDEO_CONTROLS_DESIGN[1];
        scale_rect(VIDEO_CONTROLS_VOLUME_TRACK, sx, sy)
    }

    pub(crate) fn volume_icon_rect(&self) -> [f32; 4] {
        let sx = self.size.width as f32 / VIDEO_CONTROLS_DESIGN[0];
        let sy = self.size.height as f32 / VIDEO_CONTROLS_DESIGN[1];
        let s = self.scale();
        [
            VIDEO_CONTROLS_VOLUME_ICON[0] * sx,
            VIDEO_CONTROLS_VOLUME_ICON[1] * sy,
            VIDEO_CONTROLS_VOLUME_ICON[2] * s,
            VIDEO_CONTROLS_VOLUME_ICON[3] * s,
        ]
    }

    pub(crate) fn seek_hit_rect(&self) -> [f32; 4] {
        let track = self.track_rect();
        let s = self.scale();
        let handle = VIDEO_CONTROLS_HANDLE[2] * s;
        [
            track[0] - handle * 0.5,
            track[1] - 22.0 * s,
            track[2] + handle,
            44.0 * s,
        ]
    }

    pub(crate) fn volume_hit_rect(&self) -> [f32; 4] {
        let track = self.volume_track_rect();
        let s = self.scale();
        let handle = VIDEO_CONTROLS_VOLUME_HANDLE[2] * s;
        [
            track[0] - handle * 0.5,
            track[1] - 22.0 * s,
            track[2] + handle,
            44.0 * s,
        ]
    }

    pub(crate) fn seek_fraction(&self, x: f64) -> f32 {
        let track = self.track_rect();
        ((x as f32 - track[0]) / track[2].max(1.0)).clamp(0.0, 1.0)
    }

    pub(crate) fn volume_fraction(&self, x: f64) -> f32 {
        let track = self.volume_track_rect();
        ((x as f32 - track[0]) / track[2].max(1.0)).clamp(0.0, 1.0)
    }

    pub(crate) fn hit_test(&self, cursor: PhysicalPosition<f64>) -> Option<VideoControlHit> {
        if !self.interactive() {
            return None;
        }
        let s = self.scale();
        let point = [cursor.x as f32, cursor.y as f32];
        if point_in_rect(inflate_rect(self.prev_rect(), 10.0 * s), point) {
            return Some(VideoControlHit::Previous);
        }
        if point_in_rect(inflate_rect(self.next_rect(), 10.0 * s), point) {
            return Some(VideoControlHit::Next);
        }
        if point_in_rect(inflate_rect(self.play_rect(), 10.0 * s), point) {
            return Some(VideoControlHit::PlayPause);
        }
        if point_in_rect(self.volume_hit_rect(), point) {
            return Some(VideoControlHit::Volume(self.volume_fraction(cursor.x)));
        }
        if point_in_rect(self.seek_hit_rect(), point) {
            return Some(VideoControlHit::Seek(self.seek_fraction(cursor.x)));
        }
        None
    }

    pub(crate) fn set_hover(&mut self, cursor: PhysicalPosition<f64>) -> bool {
        let s = self.scale();
        let interactive = self.interactive();
        let point = [cursor.x as f32, cursor.y as f32];
        let play = interactive && point_in_rect(inflate_rect(self.play_rect(), 10.0 * s), point);
        let prev = interactive && point_in_rect(inflate_rect(self.prev_rect(), 10.0 * s), point);
        let next = interactive && point_in_rect(inflate_rect(self.next_rect(), 10.0 * s), point);
        let seek = interactive && point_in_rect(self.seek_hit_rect(), point);
        let volume = interactive && point_in_rect(self.volume_hit_rect(), point);
        let changed = play != self.hover_play
            || prev != self.hover_prev
            || next != self.hover_next
            || (seek || self.dragging) != self.hover_seek
            || (volume || self.volume_dragging) != self.hover_volume;
        self.hover_play = play;
        self.hover_prev = prev;
        self.hover_next = next;
        self.hover_seek = seek || self.dragging;
        self.hover_volume = volume || self.volume_dragging;
        changed
    }

    pub(crate) fn set_dragging(&mut self, dragging: bool) -> bool {
        if self.dragging == dragging {
            return false;
        }
        self.dragging = dragging;
        if dragging {
            self.hover_seek = true;
        }
        true
    }

    pub(crate) fn set_volume_dragging(&mut self, dragging: bool) -> bool {
        if self.volume_dragging == dragging {
            return false;
        }
        self.volume_dragging = dragging;
        if dragging {
            self.hover_volume = true;
        }
        true
    }
}
