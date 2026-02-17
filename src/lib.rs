// Cargo.toml:
// [dependencies]
// wasm-bindgen = "0.2"
// js-sys = "0.3"
// console_error_panic_hook = "0.1"
// [dependencies.web-sys]
// version = "0.3"
// features = [
//   "Document", "Element", "HtmlInputElement", "HtmlHeadElement",
//   "HtmlCanvasElement", "CanvasRenderingContext2d", "ImageData",
//   "Window", "Storage", "Event", "EventTarget",
//   "KeyboardEvent", "MouseEvent", "console",
//   "HtmlButtonElement", "HtmlAnchorElement",
//   "Blob", "BlobPropertyBag", "Url",
//   "File", "FileList", "FileReader", "ProgressEvent",
// ]

use js_sys;
use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{
    Blob, BlobPropertyBag, CanvasRenderingContext2d, Document, FileReader, HtmlAnchorElement,
    HtmlButtonElement, HtmlCanvasElement, HtmlInputElement, ImageData, KeyboardEvent,
    ProgressEvent, Storage, Url,
};

const STORAGE_KEY: &str = "persistent_text";
const STORAGE_KEY_CPU: &str = "cpu_state";
const STORAGE_KEY_FB: &str = "framebuffer";

const WIDTH: u32 = 640;
const HEIGHT: u32 = 480;

// Memory map:
// 0x8000_0000 - 0x80FF_FFFF : RAM (1MB)
// 0x1000_0000 - 0x1004_AFFF : Framebuffer 640x480 8-bit RGB332
// 0x1010_0000 - 0x1010_000F : SiFive UART
const RAM_BASE: u32 = 0x8000_0000;
const RAM_SIZE: usize = 1 * 1024 * 1024;
const FB_START: u32 = 0x1000_0000;
const FB_SIZE: usize = (WIDTH * HEIGHT) as usize;
const UART_BASE: u32 = 0x1010_0000;
const UART_RXDATA: u32 = 0x04;

// ── UART ─────────────────────────────────────────────────────────────────────

struct Uart {
    rx_queue: VecDeque<u8>,
    tx_buffer: String,
}

impl Uart {
    fn new() -> Self {
        Self {
            rx_queue: VecDeque::new(),
            tx_buffer: String::new(),
        }
    }

    fn push_char(&mut self, c: char) {
        if c.is_ascii() {
            self.rx_queue.push_back(c as u8);
        }
    }

    fn read_rxdata(&mut self) -> u32 {
        match self.rx_queue.pop_front() {
            Some(b) => b as u32,
            None => 0x8000_0000,
        }
    }

    fn write_txdata(&mut self, value: u32) {
        let byte = (value & 0xFF) as u8;
        if byte == b'\n' {
            if !self.tx_buffer.is_empty() {
                web_sys::console::log_1(&format!("UART: {}", self.tx_buffer).into());
                self.tx_buffer.clear();
            }
        } else if byte == b'\\' || !byte.is_ascii() || byte.is_ascii_control() {
            self.tx_buffer.push_str(&format!("\\{:02x}", byte));
        } else {
            self.tx_buffer.push(byte as char);
        }
    }

    fn read_reg(&mut self, off: u32) -> u32 {
        if off == UART_RXDATA {
            self.read_rxdata()
        } else {
            0
        }
    }
    fn write_reg(&mut self, off: u32, v: u32) {
        if off == 0 {
            self.write_txdata(v);
        }
    }
}

// ── CPU ───────────────────────────────────────────────────────────────────────

struct RiscVCpu {
    regs: [u32; 32],
    pc: u32,
    ram: Vec<u8>,
}

impl RiscVCpu {
    fn new() -> Self {
        let mut cpu = Self {
            regs: [0u32; 32],
            pc: RAM_BASE,
            ram: vec![0u8; RAM_SIZE],
        };
        cpu.load_demo();
        cpu
    }

    // Demo: poll UART RX → write byte as pixel to FB → echo byte + '\n' to TX
    //
    // Register allocation:
    //   x1  = FB base   (0x1000_0000)
    //   x2  = UART base (0x1010_0000)
    //   x3  = write position (0 … FB_SIZE-1)
    //   x4  = FB_SIZE (307200 = 0x4B000)
    //   x10 = scratch / char
    //   x11 = scratch (empty flag / FB addr)
    //
    // Instruction layout (offset from RAM_BASE):
    //   0x00: lui  x1,  0x10000    x1  = 0x10000000
    //   0x04: lui  x2,  0x10100    x2  = 0x10100000
    //   0x08: addi x3,  x0,  0     x3  = 0
    //   0x0C: lui  x4,  0x4B       x4  = 0x4B000 = 307200
    // MAIN_LOOP:
    //   0x10: lw   x10, 4(x2)      read UART_RXDATA
    //   0x14: srli x11, x10, 31    x11 = empty flag (bit 31)
    //   0x18: bne  x11, x0, -8     if empty → 0x10 (MAIN_LOOP)
    //   0x1C: andi x10, x10, 0xFF  isolate byte
    //   0x20: beq  x10, x0, -16    if null  → 0x10 (MAIN_LOOP)
    //   0x24: add  x11, x1, x3     x11 = FB addr
    //   0x28: sb   x10, 0(x11)     store pixel
    //   0x2C: addi x3,  x3, 1      pos++
    //   0x30: bne  x3,  x4, +8     if not at end → 0x38 (SKIP)
    //   0x34: addi x3,  x0, 0      wrap to 0
    // SKIP:
    //   0x38: sw   x10, 0(x2)      echo char to UART TX
    //   0x3C: addi x10, x0, 10     x10 = '\n'
    //   0x40: sw   x10, 0(x2)      send newline
    //   0x44: jal  x0,  -52        → 0x10 (MAIN_LOOP)
    //
    // Branch encoding verification:
    //   bne x11,x0,-8:  imm=-8,  inst=0xFE059CE3
    //   beq x10,x0,-16: imm=-16, inst=0xFE050863
    //   bne x3,x4,+8:   imm=+8,  inst=0x00419463
    //   jal x0,-52:     imm=-52, inst=0xFCDFF06F
    fn load_demo(&mut self) {
        let prog: &[u32] = &[
            0x10000137, // 0x00: lui  x1,  0x10000
            0x10100137, // 0x04: lui  x2,  0x10100
            0x00000193, // 0x08: addi x3,  x0, 0
            0x0004B237, // 0x0C: lui  x4,  0x4B
            // MAIN_LOOP:
            0x00412503, // 0x10: lw   x10, 4(x2)
            0x01F55593, // 0x14: srli x11, x10, 31
            0xFE059CE3, // 0x18: bne  x11, x0, -8    → 0x10
            0x0FF57513, // 0x1C: andi x10, x10, 0xFF
            0xFE050863, // 0x20: beq  x10, x0, -16   → 0x10
            0x003085B3, // 0x24: add  x11, x1, x3
            0x00A58023, // 0x28: sb   x10, 0(x11)
            0x00118193, // 0x2C: addi x3,  x3, 1
            0x00419463, // 0x30: bne  x3,  x4, +8    → 0x38
            0x00000193, // 0x34: addi x3,  x0, 0
            // SKIP:
            0x00A12023, // 0x38: sw   x10, 0(x2)
            0x00A00513, // 0x3C: addi x10, x0, 10
            0x00A12023, // 0x40: sw   x10, 0(x2)
            0xFCDFF06F, // 0x44: jal  x0,  -52       → 0x10
        ];
        for (i, &w) in prog.iter().enumerate() {
            self.ram[i * 4..(i + 1) * 4].copy_from_slice(&w.to_le_bytes());
        }
    }

    // ── save / load ───────────────────────────────────────────────────────────
    // Format: [pc(4)][x1..x31(124)] = 128 bytes (2^7), x0 omitted (always 0)

    fn save_state(&self, storage: &Storage) -> Result<(), JsValue> {
        let mut hdr = [0u32; 32];
        hdr[0] = self.pc;
        hdr[1..].copy_from_slice(&self.regs[1..32]);
        let bytes: Vec<u8> = hdr.iter().flat_map(|w| w.to_le_bytes()).collect();
        storage.set_item(STORAGE_KEY_CPU, &base64_encode(&bytes))?;
        storage.set_item("cpu_ram", &base64_encode(&self.ram))?;
        Ok(())
    }

    fn load_state(&mut self, storage: &Storage) -> bool {
        let hdr_b64 = match storage.get_item(STORAGE_KEY_CPU).ok().flatten() {
            Some(s) => s,
            None => return false,
        };
        let hdr_bytes = match base64_decode(&hdr_b64) {
            Some(b) => b,
            None => return false,
        };
        if hdr_bytes.len() != 128 {
            return false;
        }
        let mut words = [0u32; 32];
        for i in 0..32 {
            words[i] = u32::from_le_bytes(hdr_bytes[i * 4..i * 4 + 4].try_into().unwrap());
        }
        self.pc = words[0];
        self.regs[0] = 0;
        self.regs[1..32].copy_from_slice(&words[1..32]);
        let ram_b64 = match storage.get_item("cpu_ram").ok().flatten() {
            Some(s) => s,
            None => return false,
        };
        let ram = match base64_decode(&ram_b64) {
            Some(b) => b,
            None => return false,
        };
        if ram.len() != RAM_SIZE {
            return false;
        }
        self.ram = ram;
        true
    }

    // ── memory access ─────────────────────────────────────────────────────────

    #[inline]
    fn ram_off(addr: u32) -> Option<usize> {
        if addr >= RAM_BASE && addr < RAM_BASE + RAM_SIZE as u32 {
            Some((addr - RAM_BASE) as usize)
        } else {
            None
        }
    }

    fn rb(&self, addr: u32, fb: &[u8], uart: &mut Uart) -> u8 {
        if addr >= UART_BASE && addr < UART_BASE + 0x10 {
            return (uart.read_reg(addr - UART_BASE) & 0xFF) as u8;
        }
        if addr >= FB_START && addr < FB_START + FB_SIZE as u32 {
            return fb[(addr - FB_START) as usize];
        }
        if let Some(o) = Self::ram_off(addr) {
            return self.ram[o];
        }
        0
    }

    fn rw(&self, addr: u32, fb: &[u8], uart: &mut Uart) -> u32 {
        if addr >= UART_BASE && addr < UART_BASE + 0x10 {
            return uart.read_reg(addr - UART_BASE);
        }
        if addr >= FB_START && addr < FB_START + FB_SIZE as u32 {
            let o = (addr - FB_START) as usize;
            return if o + 3 < FB_SIZE {
                u32::from_le_bytes(fb[o..o + 4].try_into().unwrap())
            } else {
                0
            };
        }
        if let Some(o) = Self::ram_off(addr) {
            return if o + 3 <= RAM_SIZE {
                u32::from_le_bytes(self.ram[o..o + 4].try_into().unwrap())
            } else {
                0
            };
        }
        0
    }

    fn wb(&mut self, addr: u32, v: u8, fb: &mut [u8], uart: &mut Uart) {
        if addr >= UART_BASE && addr < UART_BASE + 0x10 {
            uart.write_reg(addr - UART_BASE, v as u32);
            return;
        }
        if addr >= FB_START && addr < FB_START + FB_SIZE as u32 {
            fb[(addr - FB_START) as usize] = v;
            return;
        }
        if let Some(o) = Self::ram_off(addr) {
            self.ram[o] = v;
        }
    }

    fn ww(&mut self, addr: u32, v: u32, fb: &mut [u8], uart: &mut Uart) {
        if addr >= UART_BASE && addr < UART_BASE + 0x10 {
            uart.write_reg(addr - UART_BASE, v);
            return;
        }
        if addr >= FB_START && addr < FB_START + FB_SIZE as u32 {
            let o = (addr - FB_START) as usize;
            if o + 3 < FB_SIZE {
                fb[o..o + 4].copy_from_slice(&v.to_le_bytes());
            }
            return;
        }
        if let Some(o) = Self::ram_off(addr) {
            if o + 3 <= RAM_SIZE {
                self.ram[o..o + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
    }

    // ── step ──────────────────────────────────────────────────────────────────

    fn step(&mut self, fb: &mut [u8], uart: &mut Uart) {
        let inst = self.rw(self.pc, fb, uart);
        let opcode = inst & 0x7F;
        let rd = ((inst >> 7) & 0x1F) as usize;
        let f3 = (inst >> 12) & 0x7;
        let rs1 = ((inst >> 15) & 0x1F) as usize;
        let rs2 = ((inst >> 20) & 0x1F) as usize;
        let f7 = inst >> 25;
        let imm_i = ((inst as i32) >> 20) as u32;
        let pc = self.pc;
        self.pc = pc.wrapping_add(4);

        macro_rules! r {
            ($x:expr) => {
                self.regs[$x]
            };
        }
        macro_rules! wr {
            ($x:expr, $v:expr) => {
                if $x != 0 {
                    self.regs[$x] = $v;
                }
            };
        }

        match opcode {
            0x37 => wr!(rd, inst & 0xFFFF_F000),
            0x17 => wr!(rd, pc.wrapping_add(inst & 0xFFFF_F000)),
            0x6F => {
                let imm = sign_ext(
                    ((inst >> 31) & 1) << 20
                        | ((inst >> 12) & 0xFF) << 12
                        | ((inst >> 20) & 1) << 11
                        | ((inst >> 21) & 0x3FF) << 1,
                    21,
                );
                wr!(rd, self.pc);
                self.pc = pc.wrapping_add(imm);
            }
            0x67 => {
                let t = r!(rs1).wrapping_add(imm_i) & !1;
                wr!(rd, self.pc);
                self.pc = t;
            }
            0x63 => {
                let imm = sign_ext(
                    ((inst >> 31) & 1) << 12
                        | ((inst >> 7) & 1) << 11
                        | ((inst >> 25) & 0x3F) << 5
                        | ((inst >> 8) & 0xF) << 1,
                    13,
                );
                let taken = match f3 {
                    0 => r!(rs1) == r!(rs2),
                    1 => r!(rs1) != r!(rs2),
                    4 => (r!(rs1) as i32) < (r!(rs2) as i32),
                    5 => (r!(rs1) as i32) >= (r!(rs2) as i32),
                    6 => r!(rs1) < r!(rs2),
                    7 => r!(rs1) >= r!(rs2),
                    _ => false,
                };
                if taken {
                    self.pc = pc.wrapping_add(imm);
                }
            }
            0x03 => {
                let addr = r!(rs1).wrapping_add(imm_i);
                let v = match f3 {
                    0 => self.rb(addr, fb, uart) as i8 as u32,
                    1 => {
                        let lo = self.rb(addr, fb, uart) as u32;
                        let hi = self.rb(addr + 1, fb, uart) as u32;
                        (((hi << 8) | lo) as i16) as u32
                    }
                    2 => self.rw(addr, fb, uart),
                    4 => self.rb(addr, fb, uart) as u32,
                    5 => {
                        let lo = self.rb(addr, fb, uart) as u32;
                        let hi = self.rb(addr + 1, fb, uart) as u32;
                        (hi << 8) | lo
                    }
                    _ => 0,
                };
                wr!(rd, v);
            }
            0x23 => {
                let imm = sign_ext(((inst >> 25) & 0x7F) << 5 | (inst >> 7) & 0x1F, 12);
                let addr = r!(rs1).wrapping_add(imm);
                match f3 {
                    0 => self.wb(addr, r!(rs2) as u8, fb, uart),
                    1 => {
                        self.wb(addr, r!(rs2) as u8, fb, uart);
                        self.wb(addr + 1, (r!(rs2) >> 8) as u8, fb, uart);
                    }
                    2 => self.ww(addr, r!(rs2), fb, uart),
                    _ => {}
                }
            }
            0x13 => {
                let sh = imm_i & 0x1F;
                let v = match f3 {
                    0 => r!(rs1).wrapping_add(imm_i),
                    1 => r!(rs1) << sh,
                    2 => {
                        if (r!(rs1) as i32) < imm_i as i32 {
                            1
                        } else {
                            0
                        }
                    }
                    3 => {
                        if r!(rs1) < imm_i {
                            1
                        } else {
                            0
                        }
                    }
                    4 => r!(rs1) ^ imm_i,
                    5 => {
                        if f7 == 0x20 {
                            ((r!(rs1) as i32) >> sh) as u32
                        } else {
                            r!(rs1) >> sh
                        }
                    }
                    6 => r!(rs1) | imm_i,
                    7 => r!(rs1) & imm_i,
                    _ => 0,
                };
                wr!(rd, v);
            }
            0x33 => {
                let v = match (f3, f7) {
                    (0, 0x00) => r!(rs1).wrapping_add(r!(rs2)),
                    (0, 0x20) => r!(rs1).wrapping_sub(r!(rs2)),
                    (1, 0x00) => r!(rs1) << (r!(rs2) & 0x1F),
                    (2, 0x00) => {
                        if (r!(rs1) as i32) < (r!(rs2) as i32) {
                            1
                        } else {
                            0
                        }
                    }
                    (3, 0x00) => {
                        if r!(rs1) < r!(rs2) {
                            1
                        } else {
                            0
                        }
                    }
                    (4, 0x00) => r!(rs1) ^ r!(rs2),
                    (5, 0x00) => r!(rs1) >> (r!(rs2) & 0x1F),
                    (5, 0x20) => ((r!(rs1) as i32) >> (r!(rs2) & 0x1F)) as u32,
                    (6, 0x00) => r!(rs1) | r!(rs2),
                    (7, 0x00) => r!(rs1) & r!(rs2),
                    (0, 0x01) => (r!(rs1) as i64).wrapping_mul(r!(rs2) as i64) as u32,
                    (1, 0x01) => {
                        ((r!(rs1) as i32 as i64).wrapping_mul(r!(rs2) as i32 as i64) >> 32) as u32
                    }
                    (2, 0x01) => {
                        ((r!(rs1) as i32 as i64).wrapping_mul(r!(rs2) as u64 as i64) >> 32) as u32
                    }
                    (3, 0x01) => ((r!(rs1) as u64).wrapping_mul(r!(rs2) as u64) >> 32) as u32,
                    (4, 0x01) => {
                        if r!(rs2) == 0 {
                            u32::MAX
                        } else if r!(rs1) == 0x8000_0000 && r!(rs2) == u32::MAX {
                            0x8000_0000
                        } else {
                            ((r!(rs1) as i32).wrapping_div(r!(rs2) as i32)) as u32
                        }
                    }
                    (5, 0x01) => {
                        if r!(rs2) == 0 {
                            u32::MAX
                        } else {
                            r!(rs1).wrapping_div(r!(rs2))
                        }
                    }
                    (6, 0x01) => {
                        if r!(rs2) == 0 {
                            r!(rs1)
                        } else if r!(rs1) == 0x8000_0000 && r!(rs2) == u32::MAX {
                            0
                        } else {
                            ((r!(rs1) as i32).wrapping_rem(r!(rs2) as i32)) as u32
                        }
                    }
                    (7, 0x01) => {
                        if r!(rs2) == 0 {
                            r!(rs1)
                        } else {
                            r!(rs1).wrapping_rem(r!(rs2))
                        }
                    }
                    _ => 0,
                };
                wr!(rd, v);
            }
            _ => {}
        }
        self.regs[0] = 0;
    }
}

fn sign_ext(v: u32, bits: u32) -> u32 {
    let shift = 32 - bits;
    (((v << shift) as i32) >> shift) as u32
}

// ── App ───────────────────────────────────────────────────────────────────────

struct App {
    ctx: CanvasRenderingContext2d,
    framebuffer: Vec<u8>,
    framebuffer_rgba: Vec<u8>,
    cpu: RiscVCpu,
    uart: Uart,
    keys_pressed: HashSet<String>,
    last_render: f64,
    last_save: f64,
    storage: Storage,
}

impl App {
    fn new(ctx: CanvasRenderingContext2d, storage: Storage) -> Self {
        let mut cpu = RiscVCpu::new();
        let mut framebuffer = vec![0u8; FB_SIZE];
        if cpu.load_state(&storage) {
            if let Ok(Some(s)) = storage.get_item(STORAGE_KEY_FB) {
                if let Some(fb) = base64_decode(&s) {
                    if fb.len() == FB_SIZE {
                        framebuffer = fb;
                    }
                }
            }
        }
        Self {
            ctx,
            framebuffer,
            framebuffer_rgba: vec![0u8; WIDTH as usize * HEIGHT as usize * 4],
            cpu,
            uart: Uart::new(),
            keys_pressed: HashSet::new(),
            last_render: 0.0,
            last_save: 0.0,
            storage,
        }
    }

    fn handle_keypress(&mut self, key: &str) {
        if key.len() == 1 {
            if let Some(c) = key.chars().next() {
                self.uart.push_char(c);
            }
        } else if key == "Enter" {
            self.uart.push_char('\n');
        }
    }

    fn update(&mut self, now: f64) -> Result<(), JsValue> {
        const BATCH: u32 = 10_000;
        const RENDER_INTVL: f64 = 1000.0 / 60.0;
        const SAVE_INTVL: f64 = 1000.0;

        for _ in 0..BATCH {
            self.cpu.step(&mut self.framebuffer, &mut self.uart);
        }

        if now - self.last_render >= RENDER_INTVL {
            for i in 0..FB_SIZE {
                let c = self.framebuffer[i];
                let o = i * 4;
                self.framebuffer_rgba[o] = ((c >> 5) & 7) * 36;
                self.framebuffer_rgba[o + 1] = ((c >> 2) & 7) * 36;
                self.framebuffer_rgba[o + 2] = (c & 3) * 85;
                self.framebuffer_rgba[o + 3] = 255;
            }
            let img = ImageData::new_with_u8_clamped_array_and_sh(
                wasm_bindgen::Clamped(&self.framebuffer_rgba),
                WIDTH,
                HEIGHT,
            )?;
            self.ctx.put_image_data(&img, 0.0, 0.0)?;
            self.last_render = now;
        }

        if now - self.last_save >= SAVE_INTVL {
            let _ = self.cpu.save_state(&self.storage);
            let _ = self
                .storage
                .set_item(STORAGE_KEY_FB, &base64_encode(&self.framebuffer));
            self.last_save = now;
        }
        Ok(())
    }

    fn export_state(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(128 + RAM_SIZE + FB_SIZE);
        out.extend_from_slice(&self.cpu.pc.to_le_bytes());
        for i in 1..32 {
            out.extend_from_slice(&self.cpu.regs[i].to_le_bytes());
        }
        out.extend_from_slice(&self.cpu.ram);
        out.extend_from_slice(&self.framebuffer);
        out
    }

    fn import_state(&mut self, data: &[u8]) -> Result<(), String> {
        let expected = 128 + RAM_SIZE + FB_SIZE;
        if data.len() != expected {
            return Err(format!("bad size {} (want {})", data.len(), expected));
        }
        self.cpu.pc = u32::from_le_bytes(data[0..4].try_into().unwrap());
        self.cpu.regs[0] = 0;
        for i in 1..32usize {
            let o = i * 4;
            self.cpu.regs[i] = u32::from_le_bytes(data[o..o + 4].try_into().unwrap());
        }
        let ram_end = 128 + RAM_SIZE;
        self.cpu.ram.copy_from_slice(&data[128..ram_end]);
        self.framebuffer
            .copy_from_slice(&data[ram_end..ram_end + FB_SIZE]);
        Ok(())
    }

    fn reset_state(&mut self) {
        self.cpu = RiscVCpu::new();
        self.framebuffer = vec![0u8; FB_SIZE];
        self.uart = Uart::new();
        let _ = self.storage.remove_item(STORAGE_KEY_CPU);
        let _ = self.storage.remove_item("cpu_ram");
        let _ = self.storage.remove_item(STORAGE_KEY_FB);
    }
}

// ── wasm entry point ──────────────────────────────────────────────────────────

#[wasm_bindgen(start)]
pub fn main() -> Result<(), JsValue> {
    console_error_panic_hook::set_once();
    let window = web_sys::window().unwrap();
    let document = window.document().unwrap();
    let storage = window.local_storage()?.unwrap();
    setup_app(&document, &storage, &window)
}

// ── DOM setup ─────────────────────────────────────────────────────────────────

fn setup_app(
    document: &Document,
    storage: &Storage,
    window: &web_sys::Window,
) -> Result<(), JsValue> {
    let body = document.body().unwrap();

    let controls = document.create_element("div")?;
    controls.set_id("controls");

    let download_btn = document
        .create_element("button")?
        .dyn_into::<HtmlButtonElement>()?;
    download_btn.set_text_content(Some("💾 Save State"));

    let upload_input = document
        .create_element("input")?
        .dyn_into::<HtmlInputElement>()?;
    upload_input.set_type("file");
    upload_input.set_id("upload-input");
    upload_input.set_accept(".riscv");

    let upload_label = document.create_element("label")?;
    upload_label.set_attribute("for", "upload-input")?;
    upload_label.set_text_content(Some("📂 Load State"));
    upload_label.set_class_name("button");

    let reset_btn = document
        .create_element("button")?
        .dyn_into::<HtmlButtonElement>()?;
    reset_btn.set_text_content(Some("🔄 Reset"));

    controls.append_child(&download_btn)?;
    controls.append_child(&upload_label)?;
    controls.append_child(&upload_input)?;
    controls.append_child(&reset_btn)?;
    body.append_child(&controls)?;

    let canvas = document
        .create_element("canvas")?
        .dyn_into::<HtmlCanvasElement>()?;
    canvas.set_width(WIDTH);
    canvas.set_height(HEIGHT);
    canvas.set_id("pixel-canvas");
    let ctx = canvas
        .get_context("2d")?
        .unwrap()
        .dyn_into::<CanvasRenderingContext2d>()?;
    ctx.set_image_smoothing_enabled(false);
    body.append_child(&canvas)?;

    let input = document
        .create_element("input")?
        .dyn_into::<HtmlInputElement>()?;
    input.set_type("text");
    input.set_placeholder("Type here — characters sent to UART…");
    input.set_id("text-input");
    if let Ok(Some(saved)) = storage.get_item(STORAGE_KEY) {
        input.set_value(&saved);
    }
    let storage_c = storage.clone();
    let save_cb = Closure::wrap(Box::new(move |e: web_sys::Event| {
        if let Some(t) = e.target() {
            if let Ok(el) = t.dyn_into::<HtmlInputElement>() {
                let _ = storage_c.set_item(STORAGE_KEY, &el.value());
            }
        }
    }) as Box<dyn FnMut(_)>);
    input.add_event_listener_with_callback("input", save_cb.as_ref().unchecked_ref())?;
    save_cb.forget();
    body.append_child(&input)?;

    let style = document.create_element("style")?;
    style.set_text_content(Some(
        "
        body { font-family: monospace; padding: 20px; background: #0a0a0a; color: #0f0; }
        #controls { margin-bottom: 12px; display: flex; gap: 10px; }
        button, .button {
            padding: 8px 16px; font-size: 13px; font-family: monospace;
            border: 2px solid #0f0; border-radius: 4px;
            background: #001100; color: #0f0; cursor: pointer;
        }
        button:hover, .button:hover { background: #002200; border-color: #0ff; }
        #upload-input { display: none; }
        #pixel-canvas {
            display: block; border: 2px solid #0f0; margin-bottom: 12px;
            image-rendering: pixelated; image-rendering: crisp-edges;
        }
        #text-input {
            padding: 8px; font-size: 14px; width: 636px;
            border: 2px solid #0f0; border-radius: 4px;
            background: #001100; color: #0f0; font-family: monospace;
        }
        #text-input:focus { outline: none; border-color: #0ff; }
    ",
    ));
    document.head().unwrap().append_child(&style)?;

    let app = Rc::new(RefCell::new(App::new(ctx, storage.clone())));

    // Download
    {
        let app_c = app.clone();
        let doc_c = document.clone();
        let cb = Closure::wrap(Box::new(move || {
            let data = app_c.borrow().export_state();
            let arr = js_sys::Uint8Array::from(&data[..]);
            let parts = js_sys::Array::new();
            parts.push(&arr);
            let mut props = BlobPropertyBag::new();
            props.set_type("application/octet-stream");
            if let Ok(blob) = Blob::new_with_u8_array_sequence_and_options(&parts, &props) {
                if let Ok(url) = Url::create_object_url_with_blob(&blob) {
                    let a = doc_c
                        .create_element("a")
                        .unwrap()
                        .dyn_into::<HtmlAnchorElement>()
                        .unwrap();
                    a.set_href(&url);
                    a.set_download("riscv_state.riscv");
                    a.click();
                    let _ = Url::revoke_object_url(&url);
                }
            }
        }) as Box<dyn FnMut()>);
        download_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref())?;
        cb.forget();
    }

    // Upload
    {
        let app_c = app.clone();
        let cb = Closure::wrap(Box::new(move |e: web_sys::Event| {
            let input = e.target().unwrap().dyn_into::<HtmlInputElement>().unwrap();
            if let Some(files) = input.files() {
                if let Some(file) = files.get(0) {
                    let reader = FileReader::new().unwrap();
                    let app_c2 = app_c.clone();
                    let on_load = Closure::wrap(Box::new(move |e: ProgressEvent| {
                        let reader = e.target().unwrap().dyn_into::<FileReader>().unwrap();
                        if let Ok(result) = reader.result() {
                            if let Ok(ab) = result.dyn_into::<js_sys::ArrayBuffer>() {
                                let data = js_sys::Uint8Array::new(&ab).to_vec();
                                match app_c2.borrow_mut().import_state(&data) {
                                    Ok(()) => web_sys::console::log_1(&"State loaded.".into()),
                                    Err(msg) => web_sys::console::error_1(&msg.into()),
                                }
                            }
                        }
                    }) as Box<dyn FnMut(_)>);
                    reader.set_onload(Some(on_load.as_ref().unchecked_ref()));
                    on_load.forget();
                    let _ = reader.read_as_array_buffer(&file);
                }
            }
        }) as Box<dyn FnMut(_)>);
        upload_input.add_event_listener_with_callback("change", cb.as_ref().unchecked_ref())?;
        cb.forget();
    }

    // Reset
    {
        let app_c = app.clone();
        let cb = Closure::wrap(Box::new(move || {
            let ok = web_sys::window()
                .unwrap()
                .confirm_with_message("Reset all state? This cannot be undone.")
                .unwrap_or(false);
            if ok {
                app_c.borrow_mut().reset_state();
                web_sys::console::log_1(&"State reset.".into());
            }
        }) as Box<dyn FnMut()>);
        reset_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref())?;
        cb.forget();
    }

    setup_keyboard_events(document, app.clone())?;
    start_animation_loop(window.clone(), app)
}

fn setup_keyboard_events(document: &Document, app: Rc<RefCell<App>>) -> Result<(), JsValue> {
    let app_c = app.clone();
    let kd = Closure::wrap(Box::new(move |e: KeyboardEvent| {
        let k = e.key();
        app_c.borrow_mut().keys_pressed.insert(k.clone());
        app_c.borrow_mut().handle_keypress(&k);
    }) as Box<dyn FnMut(_)>);
    document.add_event_listener_with_callback("keydown", kd.as_ref().unchecked_ref())?;
    kd.forget();

    let app_c = app.clone();
    let ku = Closure::wrap(Box::new(move |e: KeyboardEvent| {
        app_c.borrow_mut().keys_pressed.remove(&e.key());
    }) as Box<dyn FnMut(_)>);
    document.add_event_listener_with_callback("keyup", ku.as_ref().unchecked_ref())?;
    ku.forget();
    Ok(())
}

fn start_animation_loop(window: web_sys::Window, app: Rc<RefCell<App>>) -> Result<(), JsValue> {
    let f: Rc<RefCell<Option<Closure<dyn FnMut(f64)>>>> = Rc::new(RefCell::new(None));
    let g = f.clone();
    let wc = window.clone();
    *g.borrow_mut() = Some(Closure::wrap(Box::new(move |now: f64| {
        app.borrow_mut().update(now).unwrap();
        wc.request_animation_frame(f.borrow().as_ref().unwrap().as_ref().unchecked_ref())
            .unwrap();
    }) as Box<dyn FnMut(f64)>));
    window.request_animation_frame(g.borrow().as_ref().unwrap().as_ref().unchecked_ref())?;
    Ok(())
}

// ── base64 ────────────────────────────────────────────────────────────────────

fn base64_encode(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity((data.len() + 2) / 3 * 4);
    for c in data.chunks(3) {
        let (b0, b1, b2) = (
            c[0],
            c.get(1).copied().unwrap_or(0),
            c.get(2).copied().unwrap_or(0),
        );
        s.push(T[(b0 >> 2) as usize] as char);
        s.push(T[(((b0 & 3) << 4) | (b1 >> 4)) as usize] as char);
        s.push(if c.len() > 1 {
            T[(((b1 & 0xF) << 2) | (b2 >> 6)) as usize] as char
        } else {
            '='
        });
        s.push(if c.len() > 2 {
            T[(b2 & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    s
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = s
        .bytes()
        .filter(|&b| b != b'=' && b != b'\n' && b != b'\r')
        .collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for c in bytes.chunks(4) {
        if c.len() < 2 {
            break;
        }
        let (v0, v1) = (b64v(c[0])?, b64v(c[1])?);
        out.push((v0 << 2) | (v1 >> 4));
        if c.len() > 2 {
            let v2 = b64v(c[2])?;
            out.push((v1 << 4) | (v2 >> 2));
            if c.len() > 3 {
                let v3 = b64v(c[3])?;
                out.push((v2 << 6) | v3);
            }
        }
    }
    Some(out)
}

fn b64v(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}
