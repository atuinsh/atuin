//! One frame: upload, the one scene pass, submit, read back.

use std::sync::mpsc;

use super::pipelines::{FULLSCREEN_VERTICES, QUAD_VERTICES};
use super::targets::Targets;
use super::upload::{Buffers, Drawn};
use super::{MAX_TEXTURE_DIMENSION, READBACK_TIMEOUT, RenderError, Renderer, Shared};
use crate::num::usize_from;
use crate::size::PixelSize;
use crate::spec::FrameSpec;

/// A renderer's own GPU state.
pub(super) struct Frame {
    buffers: Buffers,
    /// Made at the first render and again when the size changes.
    targets: Option<Targets>,
}

impl Frame {
    pub(super) fn new(shared: &Shared) -> Self {
        Self {
            buffers: Buffers::new(&shared.device.device, &shared.pipelines.layouts),
            targets: None,
        }
    }
}

impl Renderer {
    /// Renders `spec` into `self.out`.
    pub(super) fn draw(&mut self, spec: &FrameSpec, size: PixelSize) -> Result<(), RenderError> {
        let longest = u32::from(size.width().get().max(size.height().get()));
        if longest > MAX_TEXTURE_DIMENSION {
            return Err(RenderError::Device(format!(
                "a {}x{} frame is over the {MAX_TEXTURE_DIMENSION} px texture limit",
                size.width(),
                size.height()
            )));
        }
        let shared = &self.gpu.shared;
        let frame = &mut self.frame;
        if frame.targets.as_ref().is_some_and(|targets| targets.size != size) {
            frame.targets = None;
        }
        let targets = frame.targets.get_or_insert_with(|| Targets::new(shared, size));
        let drawn = submit(shared, &mut frame.buffers, targets, spec);
        let read = drawn.and_then(|()| read_back(shared, targets, &mut self.out));
        if read.is_err() {
            // A timed-out map may still be pending on the buffer: start the next frame afresh.
            frame.targets = None;
        }
        read
    }
}

/// Uploads, encodes the scene pass, submits, and asks for the readback buffer's map.
fn submit(
    shared: &Shared,
    buffers: &mut Buffers,
    targets: &Targets,
    spec: &FrameSpec,
) -> Result<(), RenderError> {
    let queue = &shared.device.queue;
    let drawn = buffers.write(queue, spec);
    if drawn.truncated {
        tracing::warn!(?drawn, "the frame is over the GPU caps; cut to them");
    }
    let mut encoder =
        shared.device.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("frame"),
        });
    encode_scene(&mut encoder, shared, buffers, drawn, &targets.out_view);
    encoder.copy_texture_to_buffer(
        targets.out.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &targets.readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(targets.padded_bpr),
                rows_per_image: None,
            },
        },
        targets.out.size(),
    );
    let Some(submission) = queue.submit([encoder.finish()]) else {
        let error = shared.device.sink.error();
        return Err(RenderError::Device(
            error.unwrap_or_else(|| "the frame was not submitted".to_owned()),
        ));
    };
    wait_for_map(shared, targets, submission)
}

/// The background, then every piece, shape and glyph, both layers in each, into `target`.
fn encode_scene(
    encoder: &mut wgpu::CommandEncoder,
    shared: &Shared,
    buffers: &Buffers,
    drawn: Drawn,
    target: &wgpu::TextureView,
) {
    let pipelines = &shared.pipelines;
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("scene"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                // the background pass covers every pixel
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    pass.set_bind_group(0, &buffers.group, &[]);
    pass.set_bind_group(1, &shared.atlas_group, &[]);
    pass.set_pipeline(&pipelines.bg);
    pass.draw(0..FULLSCREEN_VERTICES, 0..1);
    if drawn.pieces > 0 {
        pass.set_pipeline(&pipelines.collage);
        pass.set_vertex_buffer(0, buffers.pieces.slice(..));
        pass.draw(0..QUAD_VERTICES, 0..drawn.pieces);
    }
    if drawn.shapes > 0 {
        pass.set_pipeline(&pipelines.shapes);
        pass.set_vertex_buffer(0, buffers.shapes.slice(..));
        pass.draw(0..QUAD_VERTICES, 0..drawn.shapes);
    }
    if drawn.glyphs > 0 {
        pass.set_pipeline(&pipelines.text);
        pass.set_vertex_buffer(0, buffers.glyphs.slice(..));
        pass.draw(0..QUAD_VERTICES, 0..drawn.glyphs);
    }
}

fn wait_for_map(
    shared: &Shared,
    targets: &Targets,
    submission: wgpu::SubmissionIndex,
) -> Result<(), RenderError> {
    let (sender, mapped) = mpsc::sync_channel(1);
    targets.readback.map_async(wgpu::MapMode::Read, .., move |result| {
        // the receiver is gone only once `wait_for_map` returned, when nobody needs the result
        drop(sender.send(result));
    });
    let polled = shared.device.device.poll(wgpu::PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(READBACK_TIMEOUT),
    });
    match polled {
        Ok(_) => {}
        Err(wgpu::PollError::Timeout) => return Err(RenderError::Timeout(READBACK_TIMEOUT)),
        Err(err) => return Err(RenderError::Device(err.to_string())),
    }
    match mapped.try_recv() {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => Err(RenderError::Device(format!("the readback did not map: {err}"))),
        Err(_) => Err(RenderError::Device(
            "the readback was not mapped after its submission finished".to_owned(),
        )),
    }
}

/// Copies the mapped rows into `out` without their padding, unmaps, and checks the error sink.
fn read_back(shared: &Shared, targets: &Targets, out: &mut Vec<u8>) -> Result<(), RenderError> {
    let row_bytes = targets.size.rgba_len() / usize::from(targets.size.height().get());
    {
        let view = targets
            .readback
            .get_mapped_range(..)
            .map_err(|err| RenderError::Device(format!("the readback: {err}")))?;
        copy_rows(&view, usize_from(targets.padded_bpr), row_bytes, out);
    }
    targets.readback.unmap();
    shared.device.sink.error().map_or(Ok(()), |error| Err(RenderError::Device(error)))
}

/// `padded` rows of `padded_bpr` bytes into `out` as tight rows of `row_bytes`.
fn copy_rows(padded: &[u8], padded_bpr: usize, row_bytes: usize, out: &mut Vec<u8>) {
    out.clear();
    for row in padded.chunks_exact(padded_bpr) {
        out.extend_from_slice(row.get(..row_bytes).unwrap_or(row));
    }
}
