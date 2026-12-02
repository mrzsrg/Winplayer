//! Вывод оверлея управления в render pass.

use super::controls::VideoControls;

impl VideoControls {
    pub(crate) fn render(&mut self, pass: &mut wgpu::RenderPass<'_>, queue: &wgpu::Queue) {
        if self.alpha <= 0.001 {
            return;
        }
        if self.text_dirty {
            self.rebuild_text(queue);
        }
        let (vertices, draws) = self.build_vertices();
        if vertices.is_empty() {
            return;
        }
        let mut bytes = Vec::with_capacity(vertices.len() * 20);
        for vertex in &vertices {
            for value in vertex {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        queue.write_buffer(&self.vertex_buffer, 0, &bytes);
        pass.set_pipeline(&self.pipeline);
        pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
        for (name, start) in draws {
            let bind_group = if name == "__text" {
                &self.text_layer.bind_group
            } else {
                match self.sprites.get(name) {
                    Some(sprite) => &sprite.bind_group,
                    None => continue,
                }
            };
            pass.set_bind_group(0, bind_group, &[]);
            pass.draw(start..start + 6, 0..1);
        }
    }
}
