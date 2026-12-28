// gputest - checks src/intel_commands.rs on Windows: the places the hardware reads must hold what we mean.
//   cargo run --release
extern crate alloc;
#[path = "../../../src/intel_commands.rs"]
#[allow(dead_code)]
mod intel_commands;
use intel_commands::*;

fn main() {
    for engine in [RENDER, BLT] {
        let job = Job { engine, ring: 0x8000_3000, ring_size: 4096, tail: 0x48, tables: 0x1_2345_6000 };
        let s = state(&job);
        assert_eq!(s.len(), 1024);
        // the fixed places of intel_lrc_reg.h: (index of the register, its number, its value)
        for (at, register, value) in [
            (0x02, 0x244, 0x000F_0009), (0x04, 0x34, 0), (0x06, 0x30, 0x48), (0x08, 0x38, 0x8000_3000), (0x0A, 0x3C, 1), (0x10, 0x110, 0), (0x22, 0x3A8, 0),
            (0x24, 0x28C, 0), (0x26, 0x288, 0), (0x2C, 0x27C, 0), (0x2E, 0x278, 0), (0x30, 0x274, 1), (0x32, 0x270, 0x2345_6000), (0x54, 0x9C, 0x0100_0000),
        ] {
            assert_eq!((s[at], s[at + 1]), (engine + register, value), "engine {engine:#x}, place {at:#x}");
        }
        assert_eq!(s[0x42], engine + if engine == RENDER { 0xC8 } else { 0x200 }); // R_PWR_CLK_STATE
        assert_eq!((s[0x01], s[0x21], s[0x51]), (0x1100_101B, 0x1100_1011, 0x1100_1057));
        assert_eq!(s[0x41], if engine == RENDER { 0x1100_0001 } else { 0x1100_1001 });
        assert_eq!(s[176], 0x0500_0000);
        // every command must end exactly where the next one begins
        let mut at = 0;
        while s[at] != 0x0500_0000 {
            at += if s[at] >> 23 == 0x22 { (s[at] & 0xFF) as usize + 2 } else { assert_eq!(s[at], 0, "place {at:#x}"); 1 };
        }
    }
    assert_eq!(PAT_VALUE, 0x3B2B_1B0B_000A_0907);
    assert_eq!(descriptor(0x8000_1000, 5), 0x5_8000_1119);
    assert_eq!(fill(0x40_0000, 1024, 256, 256, 0xFFF2_7210), [0x5430_0005, 0x03F0_0400, 0, 0x0100_0100, 0x40_0000, 0, 0xFFF2_7210]);
    assert_eq!(done_blt(0x8000_0100, 7), [0x1300_4002, 0x8000_0104, 0, 7]);
    assert_eq!(done_render(0x8000_0100, 7), [0x7A00_0004, 0x0110_50A1 , 0x8000_0100, 0, 7, 0]);
    assert_eq!((on(1), off(1 << 8)), (0x1_0001, 0x0100_0000));
    println!("good");
}
