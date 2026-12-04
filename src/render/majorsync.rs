//! Port of AetherEngine's `TrueHDMajorSync`: whether a TrueHD packet's major sync says Atmos.
const FORMAT_SYNC: [u8; 4] = [0xF8, 0x72, 0x6F, 0xBA];
const SIGNATURE: [u8; 2] = [0xB7, 0x52];

/// True or false from the first major sync in the packet, None when it holds none.
pub fn is_atmos(packet: &[u8]) -> Option<bool> {
    let mut offset = 0;
    while offset + 4 <= packet.len() {
        let length = (((packet[offset] & 0x0F) as usize) << 8 | packet[offset + 1] as usize) * 2;
        if length < 4 { return None; }
        if offset + 22 <= packet.len() && packet[offset + 4..offset + 8] == FORMAT_SYNC
            && packet[offset + 12] == SIGNATURE[0] && packet[offset + 13] == SIGNATURE[1] {
            let substreams = packet[offset + 20] >> 4;
            let info = packet[offset + 21];
            return Some(substreams == 4 && info >> 7 == 1);
        }
        offset += length;
    }
    None
}
