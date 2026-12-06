//! BT.2100 limited-range 4:2:0 to limited-range BT.709.
use rusty_ffmpeg::ffi as av;
use std::sync::LazyLock;

const STEPS: usize = 4096;
type Curve = [f32; STEPS + 1];

fn curve(f: impl Fn(f32) -> f32) -> Curve {
    std::array::from_fn(|i| f(i as f32 / STEPS as f32))
}

// ST 2084 EOTF, in cd/m².
static PQ: LazyLock<Curve> = LazyLock::new(|| {
    curve(|v| {
        let p = (v as f64).powf(32.0 / 2523.0);
        let base = (p - 3424.0 / 4096.0).max(0.0) / (2413.0 / 128.0 - 2392.0 / 128.0 * p);
        (10000.0 * base.powf(16384.0 / 2610.0)) as f32
    })
});

// Inverse HLG OETF. The scene-dependent system gamma is applied to luminance below.
static HLG: LazyLock<Curve> = LazyLock::new(|| {
    curve(|v| {
        if v <= 0.5 {
            v * v / 3.0
        } else {
            (((v - 0.5599107) / 0.17883277).exp() + 0.28466892) / 12.0
        }
    })
});

static BT709: LazyLock<Curve> = LazyLock::new(|| {
    curve(|v| {
        if v < 0.018 {
            4.5 * v
        } else {
            1.099 * v.powf(0.45) - 0.099
        }
    })
});

fn lookup(table: &Curve, value: f32) -> f32 {
    table[(value.clamp(0.0, 1.0) * STEPS as f32 + 0.5) as usize]
}

fn pixel(y: u16, cb: f32, cr: f32, linear: &Curve, hlg: bool) -> [f32; 3] {
    let y = (y as f32 - 64.0) / 876.0;
    let r = lookup(linear, y + 1.4746 * cr);
    let g = lookup(linear, y - 0.164553 * cb - 0.571353 * cr);
    let b = lookup(linear, y + 1.8814 * cb);
    let luma = 0.2627 * r + 0.6780 * g + 0.0593 * b;
    // HLG reference display: 1000 nits, gamma 1.2. Reinhard shoulder at 100 nits.
    let gain = if hlg { 1000.0 * luma.powf(0.2) } else { 1.0 };
    let scale = gain / (100.0 + gain * luma);
    // Convert linear BT.2020 primaries to BT.709 before applying its OETF.
    let r709 = lookup(&BT709, scale * (1.660491 * r - 0.587641 * g - 0.07285 * b));
    let g709 = lookup(&BT709, scale * (-0.12455 * r + 1.1329 * g - 0.00835 * b));
    let b709 = lookup(&BT709, scale * (-0.018151 * r - 0.100579 * g + 1.11873 * b));
    let y709 = 0.2126 * r709 + 0.7152 * g709 + 0.0722 * b709;
    [y709, (b709 - y709) / 1.8556, (r709 - y709) / 1.5748]
}

// Both frames have matching even dimensions and disjoint, allocated libav planes.
pub(super) unsafe fn convert(src: &av::AVFrame, dst: &mut av::AVFrame) {
    let hlg = src.color_trc == av::AVCOL_TRC_ARIB_STD_B67;
    let linear = if hlg { &*HLG } else { &*PQ };
    let width = src.width as usize;
    unsafe {
        let input = |plane: usize, row: i32| {
            let offset = row as isize * src.linesize[plane] as isize;
            src.data[plane].offset(offset).cast::<u16>()
        };
        let output = |plane: usize, row: i32| {
            dst.data[plane].offset(row as isize * dst.linesize[plane] as isize)
        };
        for row in 0..src.height / 2 {
            let u = input(1, row);
            let v = input(2, row);
            let out_u = output(1, row);
            let out_v = output(2, row);
            let rows = [
                (input(0, 2 * row), output(0, 2 * row)),
                (input(0, 2 * row + 1), output(0, 2 * row + 1)),
            ];
            for col in 0..width / 2 {
                let cb = (*u.add(col) as f32 - 512.0) / 896.0;
                let cr = (*v.add(col) as f32 - 512.0) / 896.0;
                let mut sum_cb = 0.0;
                let mut sum_cr = 0.0;
                for (luma, out) in rows {
                    for x in [2 * col, 2 * col + 1] {
                        let [y, cb709, cr709] = pixel(*luma.add(x), cb, cr, linear, hlg);
                        *out.add(x) = (16.5 + 219.0 * y) as u8;
                        sum_cb += cb709;
                        sum_cr += cr709;
                    }
                }
                *out_u.add(col) = (128.5 + 56.0 * sum_cb) as u8;
                *out_v.add(col) = (128.5 + 56.0 * sum_cr) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_white_and_highlights() {
        // HLG 75% and PQ 58.1% both represent about 203 cd/m².
        for (linear, hlg, white) in [(&*HLG, true, 721), (&*PQ, false, 573)] {
            let sample = |v| pixel(v, 0.0, 0.0, linear, hlg)[0];
            assert_eq!(sample(64), 0.0);
            assert!((sample(white) - 0.819).abs() < 0.004);
            assert!(sample(white) < sample(850) && sample(850) < sample(940));
        }
    }
}
