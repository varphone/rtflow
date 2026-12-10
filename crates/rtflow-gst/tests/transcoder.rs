//! Transcoder (JPEG -> H.264) end-to-end test.
//!
//! Needs the GStreamer plugins used by the pipeline (`videotestsrc`, `jpegenc`,
//! `jpegdec`, `x264enc`), so it is ignored by default:
//!
//! ```bash
//! cargo test -p rtflow-gst --test transcoder -- --ignored
//! ```

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use rtflow_gst::encode::{Transcoder, TranscoderConfig};
use rtflow_media::{AccessUnit, Codec};
use std::time::Duration;

fn jpeg_frame() -> Vec<u8> {
    gst::init().expect("gst init");
    let pipeline = gst::Pipeline::new();
    let src = gst::ElementFactory::make("videotestsrc")
        .property("num-buffers", 1)
        .build()
        .expect("videotestsrc");
    let convert = gst::ElementFactory::make("videoconvert")
        .build()
        .expect("videoconvert");
    let encoder = gst::ElementFactory::make("jpegenc")
        .build()
        .expect("jpegenc");
    let sink = gst::ElementFactory::make("appsink")
        .build()
        .expect("appsink");
    pipeline
        .add_many([&src, &convert, &encoder, &sink])
        .expect("add elements");
    gst::Element::link_many([&src, &convert, &encoder, &sink]).expect("link");
    pipeline.set_state(gst::State::Playing).expect("playing");
    let appsink = sink.downcast::<gst_app::AppSink>().expect("appsink");
    let sample = appsink
        .try_pull_sample(gst::ClockTime::from_seconds(5))
        .expect("jpeg sample");
    let buffer = sample.buffer().expect("buffer");
    let map = buffer.map_readable().expect("mapped");
    let bytes = map.as_slice().to_vec();
    let _ = pipeline.set_state(gst::State::Null);
    bytes
}

#[test]
#[ignore = "needs GStreamer plugins (videotestsrc, jpegenc, jpegdec, x264enc)"]
fn transcodes_jpeg_frames_to_annex_b_h264() {
    let jpeg = jpeg_frame();
    assert!(
        jpeg.len() > 2 && jpeg[0] == 0xFF && jpeg[1] == 0xD8,
        "JPEG SOI"
    );

    let config = TranscoderConfig {
        width: 320,
        height: 240,
        fps: 30,
        ..TranscoderConfig::default()
    };
    let transcoder = Transcoder::new(config).expect("transcoder");

    let mut outputs = Vec::new();
    for index in 0..12u32 {
        let unit = AccessUnit {
            nal_offsets: None,
            track_id: 0,
            codec: Codec::Jpeg,
            pts: Duration::from_millis(u64::from(index) * 33),
            dts: None,
            rtp_timestamp: index * 3_000,
            is_keyframe: true,
            data: bytes::Bytes::copy_from_slice(&jpeg),
        };
        outputs.extend(transcoder.encode(unit).expect("encode"));
    }

    assert!(!outputs.is_empty(), "encoder produced no access units");
    assert!(outputs.iter().all(|unit| unit.codec == Codec::H264));
    assert!(
        outputs.iter().any(|unit| unit.is_keyframe),
        "expected at least one IDR"
    );
    assert!(
        outputs.iter().all(|unit| {
            unit.data.starts_with(&[0, 0, 0, 1]) || unit.data.starts_with(&[0, 0, 1])
        }),
        "encoder output must be Annex-B"
    );
    // Timestamps must be strictly increasing for RTP.
    let mut previous: Option<u32> = None;
    for unit in &outputs {
        if let Some(previous) = previous {
            assert!(
                unit.rtp_timestamp > previous,
                "rtp timestamps must increase ({previous} -> {})",
                unit.rtp_timestamp
            );
        }
        previous = Some(unit.rtp_timestamp);
    }
    transcoder.shutdown();
}
