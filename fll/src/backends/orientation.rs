use super::libav::{Result, check, cs};
use fll_contracts::VideoFacts;
use rusty_ffmpeg::ffi as av;
use std::{ffi::CStr, ptr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rotation {
    Upright,
    Clockwise,
    Half,
    Counterclockwise,
}

impl Rotation {
    pub(crate) fn read(video: &VideoFacts) -> Option<Self> {
        let matrix = video.display_matrix.get()?;
        let rotation = if matrix.is_empty() {
            Self::Upright
        } else {
            Self::matrix(matrix, *video.width.get()?, *video.height.get()?)?
        };
        if let Some(tag) = &video.rotate_tag {
            let tagged = match tag.trim().parse::<i32>().ok()?.rem_euclid(360) {
                0 => Self::Upright,
                90 => Self::Counterclockwise,
                180 => Self::Half,
                270 => Self::Clockwise,
                _ => return None,
            };
            return (matrix.is_empty() || tagged == rotation).then_some(tagged);
        }
        Some(rotation)
    }

    fn matrix(matrix: &[i32], width: i32, height: i32) -> Option<Self> {
        // QuickTime can translate a rotated image back into the positive quadrant.
        let &[a, b, 0, c, d, 0, x, y, 1073741824] = matrix else {
            return None;
        };
        let (rotation, dx, dy) = match (a, b, c, d) {
            (65536, 0, 0, 65536) => (Self::Upright, 0, 0),
            (0, 65536, -65536, 0) => (Self::Clockwise, height, 0),
            (-65536, 0, 0, -65536) => (Self::Half, width, height),
            (0, -65536, 65536, 0) => (Self::Counterclockwise, 0, width),
            _ => return None,
        };
        ((x, y) == (0, 0) || (x as i64, y as i64) == (dx as i64 * 65536, dy as i64 * 65536))
            .then_some(rotation)
    }

    pub(crate) fn dimensions(self, width: i32, height: i32) -> (i32, i32) {
        match self {
            Self::Clockwise | Self::Counterclockwise => (height, width),
            _ => (width, height),
        }
    }

    pub(super) fn normalize_frame(self, frame: &mut av::AVFrame) -> Result<()> {
        unsafe {
            let side = av::av_frame_get_side_data(frame, av::AV_FRAME_DATA_DISPLAYMATRIX);
            if !side.is_null() {
                if (*side).size != 36
                    || (*side).data.is_null()
                    || Self::matrix(
                        std::slice::from_raw_parts((*side).data.cast(), 9),
                        frame.width,
                        frame.height,
                    ) != Some(self)
                {
                    return Err("视频帧方向与分析结果不一致".into());
                }
                av::av_frame_remove_side_data(frame, av::AV_FRAME_DATA_DISPLAYMATRIX);
            }
        }
        Ok(())
    }
}

pub(super) struct Rotator {
    graph: *mut av::AVFilterGraph,
    source: *mut av::AVFilterContext,
    sink: *mut av::AVFilterContext,
}

impl Drop for Rotator {
    fn drop(&mut self) {
        unsafe { av::avfilter_graph_free(&mut self.graph) }
    }
}

impl Rotator {
    pub(super) fn new(
        rotation: Rotation,
        video: &av::AVCodecParameters,
        time: av::AVRational,
        threads: i32,
    ) -> Result<Option<Self>> {
        if rotation == Rotation::Upright {
            return Ok(None);
        }
        unsafe {
            let graph = av::avfilter_graph_alloc();
            if graph.is_null() {
                return Err("无法分配方向滤镜".into());
            }
            let mut filters = Self {
                graph,
                source: ptr::null_mut(),
                sink: ptr::null_mut(),
            };
            (*graph).nb_threads = threads;
            let create = |name: &CStr, args: &CStr| -> Result<*mut av::AVFilterContext> {
                let filter = av::avfilter_get_by_name(name.as_ptr());
                if filter.is_null() {
                    return Err(format!("缺少方向滤镜 {name:?}"));
                }
                let mut ctx = ptr::null_mut();
                check(av::avfilter_graph_create_filter(
                    &mut ctx,
                    filter,
                    name.as_ptr(),
                    args.as_ptr(),
                    ptr::null_mut(),
                    graph,
                ))?;
                Ok(ctx)
            };
            let args = cs(&format!(
                "video_size={}x{}:pix_fmt={}:time_base={}/{}:colorspace={}:range={}",
                video.width,
                video.height,
                video.format,
                time.num,
                time.den,
                video.color_space,
                video.color_range
            ))?;
            filters.source = create(c"buffer", &args)?;
            filters.sink = create(c"buffersink", c"")?;
            let mut last = filters.source;
            let mut append = |next| -> Result<()> {
                check(av::avfilter_link(last, 0, next, 0))?;
                last = next;
                Ok(())
            };
            match rotation {
                Rotation::Clockwise => append(create(c"transpose", c"dir=clock")?)?,
                Rotation::Counterclockwise => append(create(c"transpose", c"dir=cclock")?)?,
                Rotation::Half => {
                    append(create(c"hflip", c"")?)?;
                    append(create(c"vflip", c"")?)?;
                }
                Rotation::Upright => unreachable!(),
            }
            append(filters.sink)?;
            check(av::avfilter_graph_config(graph, ptr::null_mut()))?;
            Ok(Some(filters))
        }
    }

    pub(super) fn apply(&self, frame: &mut av::AVFrame) -> Result<()> {
        unsafe {
            // The source takes the frame reference. These spatial filters emit one frame immediately.
            check(av::av_buffersrc_add_frame(self.source, frame))?;
            check(av::av_buffersink_get_frame(self.sink, frame))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Rotation;

    #[test]
    fn accepts_camera_origin_and_rejects_other_transforms() {
        let mut matrix = [0, 65536, 0, -65536, 0, 0, 1080 << 16, 0, 1 << 30];
        let read = |m: &[i32]| Rotation::matrix(m, 1920, 1080);
        assert_eq!(read(&matrix), Some(Rotation::Clockwise));
        matrix[6] = 1;
        assert_eq!(read(&matrix), None);
        matrix[6] = 0;
        matrix[3] = 65536;
        assert_eq!(read(&matrix), None);
        matrix[3] = -65536;
        matrix[2] = 1;
        assert_eq!(read(&matrix), None);
        assert_eq!(read(&matrix[..8]), None);
    }
}
