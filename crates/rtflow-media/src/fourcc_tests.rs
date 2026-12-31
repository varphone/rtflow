use super::Codec;

#[test]
fn fourcc_roundtrip_and_known_values() {
    for codec in [
        Codec::H264,
        Codec::H265,
        Codec::AAC,
        Codec::OPUS,
        Codec::VP8,
        Codec::VP9,
        Codec::AV1,
        Codec::AC3,
        Codec::EAC3,
        Codec::MP3,
        Codec::PCMA,
        Codec::PCMU,
        Codec::G722,
        Codec::JPEG,
        Codec::H263,
        Codec::MPEG4,
        Codec::TEXT,
        Codec::SCTE35,
    ] {
        assert_eq!(Codec::from_fourcc(codec.fourcc()), codec);
    }
    assert_eq!(Codec::H264.fourcc(), *b"avc1");
    assert_eq!(Codec::H265.fourcc(), *b"hvc1");
    assert_eq!(Codec::AAC.fourcc(), *b"mp4a");
    assert_eq!(
        Codec::from_fourcc(*b"avc2"),
        Codec(u32::from_be_bytes(*b"avc2"))
    );
    assert!(!Codec::from_fourcc(*b"xxxx").is_known());
}
