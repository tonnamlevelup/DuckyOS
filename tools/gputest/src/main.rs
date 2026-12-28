// gputest - checks src/intel_commands.rs on Windows: the places the hardware reads must hold what we mean.
//   cargo run --release
extern crate alloc;
#[path = "../../../src/intel_commands.rs"]
#[allow(dead_code)]
mod intel_commands;
use intel_commands::*;

fn main() {
    for engine in [RENDER] {
        let job = Job { engine, ring: 0x8000_3000, ring_size: 4096, tail: 0x48, tables: 0x1_2345_6000, power: all_units(8), at_switch: Some((0x8000_1000, 192)) };
        let s = state(&job);
        assert_eq!(s.len(), 1024);
        // the fixed places of intel_lrc_reg.h: (index of the register, its number, its value)
        for (at, register, value) in [
            (0x02, 0x244, 0x000F_0009), (0x04, 0x34, 0), (0x06, 0x30, 0x48), (0x08, 0x38, 0x8000_3000), (0x0A, 0x3C, 1), (0x10, 0x110, 0), (0x18, 0x1C0, 0), (0x1A, 0x1C4, 0x8000_1003), (0x1C, 0x1C8, 0x980), (0x22, 0x3A8, 0),
            (0x24, 0x28C, 0), (0x26, 0x288, 0), (0x2C, 0x27C, 0), (0x2E, 0x278, 0), (0x30, 0x274, 1), (0x32, 0x270, 0x2345_6000), (0x54, 0x9C, 0x0100_0000),
        ] {
            assert_eq!((s[at], s[at + 1]), (engine + register, value), "engine {engine:#x}, place {at:#x}");
        }
        assert_eq!(s[0x42], engine + if engine == RENDER { 0xC8 } else { 0x200 }); // R_PWR_CLK_STATE
        assert_eq!(s[0x43], 0x8000_0088);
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
    assert_eq!((on(1), off(1 << 8)), (0x1_0001, 0x0100_0000));
    // where the driver rewrites the image must be the registers it means
    let s = state(&Job { engine: RENDER, ring: 5 << 12, ring_size: 4 * 4096, tail: 8, tables: 7 << 32 | 9 << 12, power: 0, at_switch: None });
    assert_eq!([s[STATE_CONTROL - 1], s[STATE_HEAD - 1], s[STATE_TAIL - 1], s[STATE_RING - 1]], [0x2244, 0x2034, 0x2030, 0x2038]);
    assert_eq!((s[STATE_RING], s[STATE_TAIL], s[STATE_TABLES.0], s[STATE_TABLES.1], s[0x0B]), (5 << 12, 8, 9 << 12, 7, 0x3001));
    assert_eq!(KEEP_STATE, 0x000F_0008);
    // every list of commands must be a chain: each command ends where the next begins
    let walk = |list: &[u32], name: &str| {
        let mut at = 0;
        while at < list.len() {
            let c = list[at];
            at += match c >> 29 {
                0 if c >> 23 == 0x0A => return,
                0 if c >> 23 < 0x10 => 1,
                0 => (c & 0xFF) as usize + 2,
                3 if c >> 27 & 3 == 1 => 1,
                3 => (c & 0xFF) as usize + 2,
                _ => panic!("{name}: word {at:#x} = {c:#x} is no command"),
            };
        }
        assert_eq!(at, list.len(), "{name}");
    };
    let blank = blank_state(0x8000_0000);
    walk(&blank, "blank state");
    assert_eq!((blank.len(), blank[0x1EA], blank[0x375], blank[0x3BF]), (960, 0x8000_0001, 0x0500_0000, 0));
    let mut ring = Vec::new();
    first_job(&mut ring, &context_fixes(false, Some(1)), 0x8000_0000);
    job(&mut ring, 0x1234_5678_9000, 0x8000_4000, 77);
    walk(&ring, "ring");
    assert_eq!(ring.iter().filter(|&&w| w == 0x22 << 23 | 19).count(), 1, "the fixes are there once");
    assert!(ring.len() % 2 == 0 && ring.windows(3).any(|w| w == [0x1880_0101, 0x5678_9000, 0x1234]));
    let mut one = Vec::new();
    job(&mut one, 0, 0, 0);
    assert!(one.len() <= 64, "a job takes {} words of the ring", one.len());
    let switch = at_switch(0x8000_0100);
    walk(&switch, "switch");
    assert_eq!(switch.len() % 16, 0);
    assert_eq!((cache_kind(0), cache_kind(1), cache_kind(2), l3_kinds(0), l3_kinds(1), l3_kinds(31)), (9, 0x38, 0x3B, 0x0030_0010, 0x0030_0030, 0x0010_0030));
    println!("good");
}
