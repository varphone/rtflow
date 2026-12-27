use super::*;

pub(super) struct TsPacket {
    pub(super) pid: u16,
    pub(super) payload_unit_start: bool,
    pub(super) continuity_counter: u8,
    pub(super) discontinuity: bool,
    pub(super) has_payload: bool,
    pub(super) payload: Vec<u8>,
}

pub(crate) struct TsReader {
    pub(super) reader: BufReader<File>,
    pub(super) packet_size: usize,
    pub(super) sync_offset: usize,
}

impl TsReader {
    pub(super) fn open(path: &Path) -> Result<Self> {
        let mut reader = BufReader::new(File::open(path)?);
        let mut probe = vec![0u8; 192 * 5];
        let read = reader.read(&mut probe)?;
        probe.truncate(read);
        let (packet_size, sync_offset) = if has_sync_pattern(&probe, 188, 0) {
            (188, 0)
        } else if has_sync_pattern(&probe, 192, 4) {
            (192, 4)
        } else {
            return Err(Error::Media(
                "file is not 188-byte TS or 192-byte M2TS".into(),
            ));
        };
        reader.seek(SeekFrom::Start(0))?;
        Ok(Self {
            reader,
            packet_size,
            sync_offset,
        })
    }

    pub(super) fn rewind(&mut self) -> Result<()> {
        self.reader.seek(SeekFrom::Start(0))?;
        Ok(())
    }

    pub(super) fn next_packet(&mut self) -> Result<Option<TsPacket>> {
        let mut packet = vec![0u8; self.packet_size];
        let mut read = 0;
        while read < packet.len() {
            let Some(dst) = packet.get_mut(read..) else {
                return Err(Error::Media("truncated MPEG-TS packet".into()));
            };
            match self.reader.read(dst)? {
                0 if read == 0 => return Ok(None),
                0 => return Err(Error::Media("truncated MPEG-TS packet".into())),
                count => read = read.saturating_add(count),
            }
        }
        let Some(data) = packet.get(self.sync_offset..self.sync_offset.saturating_add(TS_SIZE))
        else {
            return Err(Error::Media("truncated MPEG-TS packet".into()));
        };
        if data.first() != Some(&0x47) {
            return Err(Error::Media("MPEG-TS sync byte lost".into()));
        }
        let byte1 = data.get(1).copied().unwrap_or(0);
        if byte1 & 0x80 != 0 {
            return Ok(Some(TsPacket {
                pid: 0x1fff,
                payload_unit_start: false,
                continuity_counter: 0,
                discontinuity: true,
                has_payload: false,
                payload: Vec::new(),
            }));
        }
        let payload_unit_start = byte1 & 0x40 != 0;
        let pid = (u16::from(byte1 & 0x1f) << 8) | u16::from(data.get(2).copied().unwrap_or(0));
        let byte3 = data.get(3).copied().unwrap_or(0);
        let adaptation_control = (byte3 >> 4) & 3;
        if adaptation_control == 0 {
            return Err(Error::Media("reserved MPEG-TS adaptation control".into()));
        }
        let has_payload = adaptation_control & 1 != 0;
        let mut offset = 4usize;
        let mut discontinuity = false;
        if adaptation_control & 2 != 0 {
            let Some(length_byte) = data.get(offset).copied() else {
                return Err(Error::Media("invalid MPEG-TS adaptation field".into()));
            };
            let length = usize::from(length_byte);
            if offset.saturating_add(1).saturating_add(length) > TS_SIZE {
                return Err(Error::Media("invalid MPEG-TS adaptation field".into()));
            }
            if length > 0 {
                discontinuity = data
                    .get(offset.saturating_add(1))
                    .is_some_and(|byte| byte & 0x80 != 0);
            }
            offset = offset.saturating_add(1).saturating_add(length);
        }
        Ok(Some(TsPacket {
            pid,
            payload_unit_start,
            continuity_counter: byte3 & 0x0f,
            discontinuity,
            has_payload,
            payload: if has_payload {
                data.get(offset..).unwrap_or(&[]).to_vec()
            } else {
                Vec::new()
            },
        }))
    }
}

pub(super) fn has_sync_pattern(data: &[u8], packet_size: usize, offset: usize) -> bool {
    (0..4usize).all(|index| {
        data.get(offset.saturating_add(index.saturating_mul(packet_size))) == Some(&0x47)
    })
}
