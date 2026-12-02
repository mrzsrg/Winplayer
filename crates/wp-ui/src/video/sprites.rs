//! Сборка вершин спрайтов оверлея управления.

use super::controls::VideoControls;
use super::*;

impl VideoControls {
    pub(crate) fn build_vertices(&self) -> (Vec<[f32; 5]>, Vec<(&'static str, u32)>) {
        fn add(
            vertices: &mut Vec<[f32; 5]>,
            draws: &mut Vec<(&'static str, u32)>,
            name: &'static str,
            rect: [f32; 4],
            uv: [f32; 4],
            design: [f32; 2],
            alpha: f32,
        ) {
            let start = vertices.len() as u32;
            push_overlay_quad(vertices, rect, uv, design, alpha);
            draws.push((name, start));
        }

        let design = [self.size.width as f32, self.size.height as f32];
        let sx = design[0] / VIDEO_CONTROLS_DESIGN[0];
        let sy = design[1] / VIDEO_CONTROLS_DESIGN[1];
        let s = sy;
        let mut vertices = Vec::with_capacity(MAX_VIDEO_CONTROLS_VERTICES);
        let mut draws = Vec::with_capacity(8);

        add(
            &mut vertices,
            &mut draws,
            "video_track",
            scale_rect(VIDEO_CONTROLS_TRACK, sx, sy),
            [0.0, 0.0, 1.0, 1.0],
            design,
            self.alpha,
        );

        let progress = self.progress();
        if progress > 0.001 {
            add(
                &mut vertices,
                &mut draws,
                "video_fill",
                [
                    VIDEO_CONTROLS_FILL[0] * sx,
                    VIDEO_CONTROLS_FILL[1] * sy,
                    VIDEO_CONTROLS_FILL[2] * sx * progress,
                    VIDEO_CONTROLS_FILL[3] * sy,
                ],
                [0.0, 0.0, progress, 1.0],
                design,
                self.alpha,
            );
        }

        let track = self.track_rect();
        let handle_width = VIDEO_CONTROLS_HANDLE[2] * s;
        let handle_height = VIDEO_CONTROLS_HANDLE[3] * s;
        let handle_x = track[0] + track[2] * progress - handle_width * 0.5;
        let handle_y =
            (VIDEO_CONTROLS_HANDLE[1] + VIDEO_CONTROLS_HANDLE[3] * 0.5) * s - handle_height * 0.5;
        add(
            &mut vertices,
            &mut draws,
            "video_handle",
            [handle_x, handle_y, handle_width, handle_height],
            [0.0, 0.0, 1.0, 1.0],
            design,
            self.alpha,
        );

        let core = [
            handle_x + (VIDEO_CONTROLS_HANDLE_CORE[0] - VIDEO_CONTROLS_HANDLE[0]) * s,
            handle_y + (VIDEO_CONTROLS_HANDLE_CORE[1] - VIDEO_CONTROLS_HANDLE[1]) * s,
            VIDEO_CONTROLS_HANDLE_CORE[2] * s,
            VIDEO_CONTROLS_HANDLE_CORE[3] * s,
        ];
        let hover = [
            handle_x + (VIDEO_CONTROLS_HANDLE_HOVER[0] - VIDEO_CONTROLS_HANDLE[0]) * s,
            handle_y + (VIDEO_CONTROLS_HANDLE_HOVER[1] - VIDEO_CONTROLS_HANDLE[1]) * s,
            VIDEO_CONTROLS_HANDLE_HOVER[2] * s,
            VIDEO_CONTROLS_HANDLE_HOVER[3] * s,
        ];
        if self.hover_seek || self.dragging {
            add(
                &mut vertices,
                &mut draws,
                "video_handle_hover",
                hover,
                [0.0, 0.0, 1.0, 1.0],
                design,
                self.alpha,
            );
        } else {
            add(
                &mut vertices,
                &mut draws,
                "video_handle_core",
                core,
                [0.0, 0.0, 1.0, 1.0],
                design,
                self.alpha,
            );
        }

        // Кнопки переключения треков: та же группа, что play/pause, но
        // слева и справа. При наведении слегка увеличиваются, как play.
        for (name, spec, hovered) in [
            ("video_prev", VIDEO_CONTROLS_PREV, self.hover_prev),
            ("video_next", VIDEO_CONTROLS_NEXT, self.hover_next),
        ] {
            let rect = self.side_button_rect(spec);
            let scale = if hovered { 1.12 } else { 1.0 };
            let width = rect[2] * scale;
            let height = rect[3] * scale;
            add(
                &mut vertices,
                &mut draws,
                name,
                [
                    rect[0] + (rect[2] - width) * 0.5,
                    rect[1] + (rect[3] - height) * 0.5,
                    width,
                    height,
                ],
                [0.0, 0.0, 1.0, 1.0],
                design,
                self.alpha,
            );
        }

        let icon = if self.playing {
            "video_pause"
        } else {
            "video_play"
        };
        let icon_scale = if self.hover_play { 1.12 } else { 1.0 };
        let icon_width = VIDEO_CONTROLS_PLAY[2] * s * icon_scale;
        let icon_height = VIDEO_CONTROLS_PLAY[3] * s * icon_scale;
        let icon_center_y = (VIDEO_CONTROLS_PLAY[1] + VIDEO_CONTROLS_PLAY[3] * 0.5) * sy;
        add(
            &mut vertices,
            &mut draws,
            icon,
            [
                design[0] * 0.5 - icon_width * 0.5,
                icon_center_y - icon_height * 0.5,
                icon_width,
                icon_height,
            ],
            [0.0, 0.0, 1.0, 1.0],
            design,
            self.alpha,
        );

        // Громкость: иконка, шкала, заливка и ползунок того же вида, что
        // у прогресса, но шкала короткая и стоит справа.
        add(
            &mut vertices,
            &mut draws,
            "video_volume_icon",
            self.volume_icon_rect(),
            [0.0, 0.0, 1.0, 1.0],
            design,
            self.alpha,
        );

        let volume = self.volume;
        add(
            &mut vertices,
            &mut draws,
            "video_volume_track",
            self.volume_track_rect(),
            [0.0, 0.0, 1.0, 1.0],
            design,
            self.alpha,
        );
        if volume > 0.001 {
            add(
                &mut vertices,
                &mut draws,
                "video_volume_fill",
                [
                    VIDEO_CONTROLS_VOLUME_FILL[0] * sx,
                    VIDEO_CONTROLS_VOLUME_FILL[1] * sy,
                    VIDEO_CONTROLS_VOLUME_FILL[2] * sx * volume,
                    VIDEO_CONTROLS_VOLUME_FILL[3] * sy,
                ],
                [0.0, 0.0, volume, 1.0],
                design,
                self.alpha,
            );
        }

        let volume_track = self.volume_track_rect();
        let volume_handle_width = VIDEO_CONTROLS_VOLUME_HANDLE[2] * s;
        let volume_handle_height = VIDEO_CONTROLS_VOLUME_HANDLE[3] * s;
        let volume_handle_x =
            volume_track[0] + volume_track[2] * volume - volume_handle_width * 0.5;
        let volume_handle_y =
            (VIDEO_CONTROLS_VOLUME_HANDLE[1] + VIDEO_CONTROLS_VOLUME_HANDLE[3] * 0.5) * sy
                - volume_handle_height * 0.5;
        add(
            &mut vertices,
            &mut draws,
            "video_volume_handle",
            [
                volume_handle_x,
                volume_handle_y,
                volume_handle_width,
                volume_handle_height,
            ],
            [0.0, 0.0, 1.0, 1.0],
            design,
            self.alpha,
        );

        let volume_core = [
            volume_handle_x
                + (VIDEO_CONTROLS_VOLUME_HANDLE_CORE[0] - VIDEO_CONTROLS_VOLUME_HANDLE[0]) * s,
            volume_handle_y
                + (VIDEO_CONTROLS_VOLUME_HANDLE_CORE[1] - VIDEO_CONTROLS_VOLUME_HANDLE[1]) * s,
            VIDEO_CONTROLS_VOLUME_HANDLE_CORE[2] * s,
            VIDEO_CONTROLS_VOLUME_HANDLE_CORE[3] * s,
        ];
        let volume_hover = [
            volume_handle_x
                + (VIDEO_CONTROLS_VOLUME_HANDLE_HOVER[0] - VIDEO_CONTROLS_VOLUME_HANDLE[0]) * s,
            volume_handle_y
                + (VIDEO_CONTROLS_VOLUME_HANDLE_HOVER[1] - VIDEO_CONTROLS_VOLUME_HANDLE[1]) * s,
            VIDEO_CONTROLS_VOLUME_HANDLE_HOVER[2] * s,
            VIDEO_CONTROLS_VOLUME_HANDLE_HOVER[3] * s,
        ];
        if self.hover_volume || self.volume_dragging {
            add(
                &mut vertices,
                &mut draws,
                "video_volume_handle_hover",
                volume_hover,
                [0.0, 0.0, 1.0, 1.0],
                design,
                self.alpha,
            );
        } else {
            add(
                &mut vertices,
                &mut draws,
                "video_volume_handle_core",
                volume_core,
                [0.0, 0.0, 1.0, 1.0],
                design,
                self.alpha,
            );
        }

        if self.font.is_some() {
            let strip_top = self.strip_top();
            add(
                &mut vertices,
                &mut draws,
                "__text",
                [0.0, strip_top, design[0], self.strip_height() as f32],
                [0.0, 0.0, 1.0, 1.0],
                design,
                self.alpha,
            );
        }

        (vertices, draws)
    }
}
