//! CRC64-ECMA corruption detection shared by native analysis formats.
const fn table() -> [u64; 256] {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        let mut value = (byte as u64) << 56;
        let mut bit = 0;
        while bit < 8 {
            value = if value & (1 << 63) != 0 {
                (value << 1) ^ 0x42f0_e1eb_a9ea_3693
            } else {
                value << 1
            };
            bit += 1;
        }
        table[byte] = value;
        byte += 1;
    }
    table
}
const CRC: [u64; 256] = table();
/// Continue a CRC64-ECMA checksum, starting from zero for a new message.
pub fn update(mut state: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        state = CRC[((state >> 56) as u8 ^ byte) as usize] ^ (state << 8);
    }
    state
}
