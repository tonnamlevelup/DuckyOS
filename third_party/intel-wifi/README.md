# Firmware ของการ์ด Wi-Fi Intel AC 3168

ตัวไฟล์ยังไม่ได้อยู่ใน repo นี้ เก็บไว้นอกโปรเจกต์ที่ `../dl/iwlwifi-3168/`

| | |
|---|---|
| ไฟล์ | `iwlwifi-3168-29.ucode` (1,036,288 ไบต์) |
| ที่มา | https://gitlab.com/kernel-firmware/linux-firmware `intel/iwlwifi/iwlwifi-3168-29.ucode` ดาวน์โหลด 2026-12-22 |
| รุ่น | 29.0bd893f3.0 |
| SHA-256 | `3afae7bf4bb5fbb83a895ec7ad097b9fd20b7d8794f405c2823cbea5284e65c3` |
| Licence | `LICENCE.iwlwifi-firmware` ของ Intel |

## เงื่อนไขที่ต้องทำตาม
- แจกต่อได้ในรูปไฟล์เดิม ห้ามแก้ไข และต้องแนบข้อความลิขสิทธิ์กับคำปฏิเสธความรับผิดชอบของ Intel ไปด้วย
- ห้าม reverse engineer / disassemble ตัว firmware (อ่านได้แค่หัวไฟล์ที่บอกว่าส่วนไหนโหลดไปที่ไหน)
- ห้ามใช้ชื่อ Intel โฆษณาโปรเจกต์
- สิทธิ์ในสิทธิบัตรให้เฉพาะเมื่อใช้คู่กับ OS ที่มี licence แบบ open source ที่ OSI รับรอง

## โครงสร้าง (จากหัวไฟล์)
หัว 88 ไบต์ (ศูนย์, `0x0a4c5749`, ชื่อ, รุ่น, build) แล้วเป็นชิ้น TLV: ชนิด u32, ความยาว u32, ข้อมูล (เติมให้หาร 4 ลงตัว)

- ชนิด 20 = ชุด INIT (โหลดก่อน เพื่อปรับเทียบวิทยุ), ชนิด 19 = ชุดใช้งานจริง (RT), ชนิด 21 = ตอนพักเครื่อง (ยังไม่ใช้)
- แต่ละชุดมี 4 ส่วน: ที่อยู่ปลายทาง u32 (`0x800000`, `0x0`, `0x40000`, และ `0xffffcccc` = ตัวคั่น) ตามด้วยข้อมูล
- ชนิด 22 = ค่าเริ่มของการปรับเทียบ, 23 = ความสามารถวิทยุ (`0x110018`), 29/30 = ความสามารถของ API

# Intel Wireless-AC 8265 (Dell Latitude 7480 ของผู้ใช้)

| | |
|---|---|
| ไฟล์ | `iwlwifi-8265-36.ucode` (2,432,528 ไบต์) เก็บนอกโปรเจกต์ที่ `../dl/iwlwifi-8265/` ห้ามใส่ใน repo |
| ที่มา | https://gitlab.com/kernel-firmware/linux-firmware `intel/iwlwifi/iwlwifi-8265-36.ucode` ดาวน์โหลด 2026-12-27 (ผู้ใช้อนุญาต) |
| SHA-256 | `1336afcd028ed094d1fe33893c84c273bb5711be52970040344a75a12f276d56` |

ใส่ลงแผ่นบูตของตัวเอง: `python tools\mkuefi.py DuckyOS.efi os-uefi-4096.img 4096 ..\dl\iwlwifi-8265\iwlwifi-8265-36.ucode`

## ที่มาของความรู้ใน src/iwl.rs

ลำดับการสั่งงานการ์ดและเลขรีจิสเตอร์อ่านจาก `sys/dev/pci/if_iwm.c` 1.419 และ `if_iwmreg.h` ของ OpenBSD (อ่านเป็นเอกสาร แล้วเขียนใหม่เป็น Rust):

    Copyright (c) 2014, 2016 genua gmbh <info@genua.de>, Author: Stefan Sperling <stsp@openbsd.org>
    Copyright (c) 2014 Fixup Software Ltd.
    Copyright (c) 2017 Stefan Sperling <stsp@openbsd.org>
    Copyright (c) 2007-2010 Damien Bergamini <damien.bergamini@free.fr>

    Permission to use, copy, modify, and distribute this software for any
    purpose with or without fee is hereby granted, provided that the above
    copyright notice and this permission notice appear in all copies.

    THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
    WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
    MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
    ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
    WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
    ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
    OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.

ไฟล์นั้นอ้างอิงส่วนที่เป็น BSD ของไดรเวอร์ iwlwifi:

    Copyright(c) 2005 - 2013 Intel Corporation. All rights reserved.
    Copyright(c) 2013 - 2015 Intel Mobile Communications GmbH
    Copyright(c) 2016 Intel Deutschland GmbH
    All rights reserved.

    Redistribution and use in source and binary forms, with or without modification, are permitted provided that the
    following conditions are met:
     * Redistributions of source code must retain the above copyright notice, this list of conditions and the following
       disclaimer.
     * Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following
       disclaimer in the documentation and/or other materials provided with the distribution.
     * Neither the name Intel Corporation nor the names of its contributors may be used to endorse or promote products
       derived from this software without specific prior written permission.

    THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES,
    INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
    DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
    SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
    SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY,
    WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
    OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
