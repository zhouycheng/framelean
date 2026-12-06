use super::{Result, Scale, av, thumbnail};
use crate::backends::orientation::Rotation;
use fll_contracts::MediaFacts;
use serde::Serialize;
use std::{
    ffi::{CStr, c_char},
    ptr,
};

const SIDE: usize = 256;

unsafe extern "C" {
    fn framelean_classify(
        rgba: *const u8,
        side: usize,
        orientation: u32,
        label: *mut c_char,
        capacity: usize,
        confidence: *mut f32,
    ) -> u32;
}

#[derive(Serialize)]
pub(super) struct Topic {
    pub start_us: i64,
    end_us: i64,
    label: String,
    confidence_milli: u32,
    sample_us: i64,
}

pub(super) struct Classifier {
    scale: Scale,
    pixels: Vec<u8>,
    orientation: u32,
    next_us: i64,
    pending: Option<Topic>,
    pub topics: Vec<Topic>,
    pub revision: u32,
    pub inferences: u64,
}

impl Classifier {
    pub fn new(media: &MediaFacts) -> Result<Self> {
        let rotation = media
            .tracks
            .iter()
            .find_map(|t| t.video.as_ref())
            .and_then(Rotation::read)
            .ok_or("无法确认本地识别的画面方向")?;
        // CGImagePropertyOrientation uses EXIF values.
        let orientation = match rotation {
            Rotation::Upright => 1,
            Rotation::Clockwise => 6,
            Rotation::Half => 3,
            Rotation::Counterclockwise => 8,
        };
        Ok(Self {
            scale: Scale(ptr::null_mut()),
            pixels: vec![0; SIDE * SIDE * 4],
            orientation,
            next_us: 0,
            pending: None,
            topics: vec![],
            revision: 0,
            inferences: 0,
        })
    }

    pub fn observe(
        &mut self,
        frame: &av::AVFrame,
        time: i64,
        cut: bool,
        duration: i64,
    ) -> Result<()> {
        if !cut && time < self.next_us {
            return Ok(());
        }
        thumbnail(&mut self.scale, frame, &mut self.pixels, SIDE, SIDE)?;
        let mut label = [0; 256];
        let mut confidence = 0.0;
        self.revision = unsafe {
            framelean_classify(
                self.pixels.as_ptr(),
                SIDE,
                self.orientation,
                label.as_mut_ptr(),
                label.len(),
                &mut confidence,
            )
        };
        if self.revision == 0 {
            return Err("Vision 本地内容识别失败".into());
        }
        self.inferences += 1;
        self.next_us = time.saturating_add(2_000_000);
        let label = if confidence < 0.45 {
            "unknown".to_owned()
        } else {
            unsafe { CStr::from_ptr(label.as_ptr()) }
                .to_string_lossy()
                .into_owned()
        };
        let mut topic = Topic {
            start_us: time,
            end_us: duration,
            label,
            confidence_milli: (confidence * 1000.0).round() as u32,
            sample_us: time,
        };
        let topic_count = self.topics.len();
        if let Some(last) = self.topics.last_mut() {
            let pending = self.pending.take();
            if last.label == topic.label {
                return Ok(());
            }
            // Without a hard cut, require two consecutive samples of the new category.
            if !cut {
                if confidence < 0.65 {
                    return Ok(());
                }
                if let Some(first) = pending.filter(|p| p.label == topic.label) {
                    topic = first;
                } else {
                    self.pending = Some(topic);
                    return Ok(());
                }
            }
            if topic_count >= 4096 {
                return Err("主题数量超过 4096，请分段分析".into());
            }
            last.end_us = topic.start_us;
        } else {
            topic.start_us = 0;
        }
        self.topics.push(topic);
        Ok(())
    }
}
