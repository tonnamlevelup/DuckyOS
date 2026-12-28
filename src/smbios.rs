// smbios.rs — ยี่ห้อและรุ่นของเครื่องจากตาราง SMBIOS ที่ firmware ทิ้งไว้ใน RAM (ตัวบูต UEFI กับเคอร์เนลใช้ร่วมกัน)
//
// ตารางเป็นก้อนเรียงต่อกัน แต่ละก้อน = หัว (ชนิด, ยาวกี่ไบต์, เลข) + ข้อมูล แล้วตามด้วยข้อความหลายอันที่จบด้วย 0
// ข้อมูลไม่เก็บข้อความตรง ๆ แต่บอกว่าเป็น "ข้อความที่เท่าไร" ก้อนชนิด 1 = ตัวเครื่อง ช่องที่ 5 = ชื่อรุ่น

pub fn product(table: &[u8]) -> Option<&[u8]> {
    let mut at = 0;
    while at + 4 <= table.len() {
        let (kind, length) = (table[at], table[at + 1] as usize);
        if length < 4 || kind == 127 {
            return None;
        }
        let texts = table.get(at + length..)?;
        if kind == 1 && length > 5 {
            let which = (table[at + 5] as usize).checked_sub(1)?;
            let text = texts.split(|&b| b == 0).nth(which)?;
            return Some(text.trim_ascii()).filter(|t| !t.is_empty() && t.len() <= 64 && t.iter().all(|b| (32..127).contains(b)));
        }
        at += length + texts.windows(2).position(|w| w == [0, 0])? + 2;
    }
    None
}
