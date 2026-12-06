//! Inventory HDR metadata before planning, including side data on later frames.
use super::{DOVI, check_source};
use crate::{
    Operation,
    backends::libav::{self, check},
};
use fll_contracts::{MediaError, MediaFacts};
use rusty_ffmpeg::ffi as av;
use std::ptr;

const RPU: &str = "Dolby Vision RPU Data";
const SEI: &str = "H.26[45] User Data Unregistered SEI message";
const AMBIENT: &str = "Ambient viewing environment";
const MASTERING: &str = "Mastering display metadata";
const LIGHT: &str = "Content light level metadata";
const PLUS: &str = "HDR10+ Dynamic Metadata (SMPTE 2094-40)";
const VIVID: &str = "HDR Dynamic Metadata CUVA 005.1 2021 (Vivid)";
const APP5: &str = "HDR Dynamic Metadata SMPTE2094-50";

pub(crate) fn loss_consequence(name: &str) -> Option<&'static str> {
    Some(match name {
        DOVI => "输出使用兼容基础层，播放器无法启用杜比视界",
        RPU => "杜比视界逐场景亮度与色彩调整将丢失",
        AMBIENT => "播放器无法依据原始环境光信息调整显示",
        MASTERING => "显示设备将无法读取原始母版显示器的色域和亮度信息",
        LIGHT => "显示设备将无法读取原始峰值和帧平均亮度上限",
        PLUS | VIVID | APP5 => "播放器将无法使用原始动态 HDR 映射信息",
        SEI => "原始视频中的自定义 SEI 附加数据将丢失",
        _ => return None,
    })
}

pub(crate) fn handled_side_data(name: &str) -> bool {
    loss_consequence(name).is_some()
}

// Encoder signatures are regenerated on transcode. Other private SEI can carry camera data.
fn encoder_signature(data: &[u8], generated_vt: bool) -> bool {
    let Some((uuid, payload)) = data.split_at_checked(16) else {
        return false;
    };
    (uuid == 0xdc45e9bde6d948b7962cd820d923eeef_u128.to_be_bytes()
        && payload.starts_with(b"x264 - "))
        || (uuid == 0x2ca2de09b51747dbbb55a4fe7fc2fc4e_u128.to_be_bytes()
            && payload.starts_with(b"x265 ("))
        || (uuid == 0x8fbb6c747c3e4f789f078cb35d3c177e_u128.to_be_bytes()
            && payload == b"Elemental Video Engine(tm) www.elementaltechnologies.com")
        // Apple camera and screen recordings share this UUID. Only our own VT output
        // can carry the regenerated quality (03) or constrained bitrate (04) record.
        || (generated_vt
            && uuid == 0x47564adc5c4c433f94efc5113cd143a8_u128.to_be_bytes()
            && payload.len() == 29
            && matches!(&payload[..11], [1, 0, 0, 0, 3 | 4, 3, 0, 0, 0, 1 | 3, 2])
            && payload[15] == 0x0b
            && payload[24..] == [0x0c, 3, 0x91, 0x3f, 1])
}

// The side-data buffer must remain valid for the duration of this call.
pub(crate) unsafe fn frame_item(side: &av::AVFrameSideData) -> Option<&'static str> {
    unsafe { classify(side, false) }
}

unsafe fn classify(side: &av::AVFrameSideData, generated_vt: bool) -> Option<&'static str> {
    Some(match side.type_ {
        av::AV_FRAME_DATA_DOVI_RPU_BUFFER | av::AV_FRAME_DATA_DOVI_METADATA => RPU,
        av::AV_FRAME_DATA_AMBIENT_VIEWING_ENVIRONMENT => AMBIENT,
        av::AV_FRAME_DATA_MASTERING_DISPLAY_METADATA => MASTERING,
        av::AV_FRAME_DATA_CONTENT_LIGHT_LEVEL => LIGHT,
        av::AV_FRAME_DATA_DYNAMIC_HDR_PLUS => PLUS,
        av::AV_FRAME_DATA_DYNAMIC_HDR_VIVID => VIVID,
        av::AV_FRAME_DATA_DYNAMIC_HDR_SMPTE_2094_APP5 => APP5,
        av::AV_FRAME_DATA_SEI_UNREGISTERED => {
            if !side.data.is_null()
                && encoder_signature(
                    unsafe { std::slice::from_raw_parts(side.data, side.size) },
                    generated_vt,
                )
            {
                return None;
            }
            SEI
        }
        _ => return None,
    })
}

pub(crate) fn scan_metadata(
    path: &str,
    facts: &mut MediaFacts,
    op: &Operation,
    generated_vt: bool,
) -> fll_contracts::Result<()> {
    for track in &mut facts.tracks {
        if !matches!(track.codec.get().map(String::as_str), Some("h264" | "hevc")) {
            continue;
        }
        let Some(video) = &track.video else { continue };
        let hdr = matches!(
            video.color.transfer.get().map(String::as_str),
            Some("arib-std-b67" | "smpte2084")
        );
        op.check()?;
        if hdr {
            op.progress("scanning", None, None);
        }
        let result = scan_track(
            path,
            track.index,
            &mut track.side_data,
            hdr,
            op,
            generated_vt,
        );
        op.check()?;
        result.map_err(|e| MediaError::new("media_unreadable", "analysis", e))?;
    }
    Ok(())
}

fn scan_track(
    path: &str,
    index: u32,
    items: &mut Vec<String>,
    hdr: bool,
    op: &Operation,
    generated_vt: bool,
) -> Result<(), String> {
    let input = libav::Input::open(path, op)?;
    let stream = *libav::streams(&input)
        .get(index as usize)
        .ok_or("视频轨已变化")?;
    unsafe {
        let params = &*(*stream).codecpar;
        if check_source(params).is_err() {
            items.push("Unsupported Dolby Vision configuration".into());
            return Ok(());
        }
        let codec = av::avcodec_find_decoder(params.codec_id);
        let decoder = libav::codec(codec)?;
        check(av::avcodec_parameters_to_context(decoder.0, params))?;
        (*decoder.0).thread_count = 2;
        (*decoder.0).pkt_timebase = (*stream).time_base;
        (*decoder.0).err_recognition = av::AV_EF_EXPLODE as i32;
        check(av::avcodec_open2(decoder.0, codec, ptr::null_mut()))?;
        let packet = libav::packet()?;
        let frame = libav::frame()?;
        'packets: loop {
            op.check().map_err(|e| e.message)?;
            let status = av::av_read_frame(input.0, packet.0);
            let eof = status == av::AVERROR_EOF;
            if eof {
                check(av::avcodec_send_packet(decoder.0, ptr::null()))?;
            } else {
                check(status)?;
                if (*packet.0).stream_index != index as i32 {
                    av::av_packet_unref(packet.0);
                    continue;
                }
                check(av::avcodec_send_packet(decoder.0, packet.0))?;
                av::av_packet_unref(packet.0);
            }
            loop {
                let n = av::avcodec_receive_frame(decoder.0, frame.0);
                if matches!(n, -35 | -11 | av::AVERROR_EOF) {
                    break;
                }
                check(n)?;
                let f = &*frame.0;
                if f.decode_error_flags != 0 || f.flags & av::AV_FRAME_FLAG_CORRUPT as i32 != 0 {
                    return Err("元数据扫描遇到损坏的视频帧".into());
                }
                for i in 0..f.nb_side_data {
                    let side = &**f.side_data.add(i as usize);
                    if let Some(name) = classify(side, generated_vt)
                        && !items.iter().any(|item| item == name)
                    {
                        items.push(name.into());
                    }
                }
                // SDR transcodes reject any newly discovered metadata in the encoder loop.
                if !hdr {
                    break 'packets;
                }
            }
            if eof {
                break;
            }
        }
    }
    if items.iter().any(|s| s == RPU) && !items.iter().any(|s| s == DOVI) {
        items.push("Unsupported Dolby Vision configuration".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_encoder_sei_is_exempt() {
        let mut data = 0xdc45e9bde6d948b7962cd820d923eeef_u128
            .to_be_bytes()
            .to_vec();
        assert!(!encoder_signature(&data, false));
        data.extend_from_slice(b"x264 - core 165");
        assert!(encoder_signature(&data, false));
        data[0] ^= 1;
        assert!(!encoder_signature(&data, false));
        assert!(!encoder_signature(b"short", true));
    }

    #[test]
    fn elemental_requires_the_entire_encoder_record() {
        let mut data = 0x8fbb6c747c3e4f789f078cb35d3c177e_u128
            .to_be_bytes()
            .to_vec();
        assert!(!encoder_signature(&data, false));
        data.extend_from_slice(b"Elemental Video Engine(tm) www.elementaltechnologies.com");
        assert!(encoder_signature(&data, false));
        assert!(!encoder_signature(&data[..71], false));
        for index in [0, 16, 71] {
            data[index] ^= 1;
            assert!(!encoder_signature(&data, false));
            data[index] ^= 1;
        }
        data.extend_from_slice(b"private");
        assert!(!encoder_signature(&data, true));
    }

    #[test]
    fn vt_signature_requires_private_output_and_known_layout() {
        let mut data = 0x47564adc5c4c433f94efc5113cd143a8_u128
            .to_be_bytes()
            .to_vec();
        data.extend_from_slice(&[
            1, 0, 0, 0, 3, 3, 0, 0, 0, 1, 2, 0, 10, 31, 255, 11, 0, 0, 0, 0, 0, 0, 243, 222, 12, 3,
            145, 63, 1,
        ]);
        assert!(encoder_signature(&data, true));
        assert!(!encoder_signature(&data, false));
        data[20] = 4;
        data[25] = 3;
        assert!(encoder_signature(&data, true));
        assert!(!encoder_signature(&data, false));
        for index in [0, 16, 20, 25, 31, 40, 44] {
            let mut unknown = data.clone();
            unknown[index] ^= 0xff;
            assert!(!encoder_signature(&unknown, true));
        }
        data.extend_from_slice(&[13, 255, 255, 255, 255]);
        assert!(!encoder_signature(&data, true));
    }
}
