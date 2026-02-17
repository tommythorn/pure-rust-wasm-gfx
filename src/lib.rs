// Cargo.toml dependencies:
// [dependencies]
// wasm-bindgen = "0.2"
// web-sys = { version = "0.3", features = ["Document", "Element", "HtmlInputElement", "HtmlHeadElement", "HtmlCanvasElement", "CanvasRenderingContext2d", "ImageData", "Window", "Storage", "Event", "EventTarget", "KeyboardEvent", "MouseEvent", "console", "HtmlButtonElement", "HtmlAnchorElement", "Blob", "BlobPropertyBag", "Url", "File", "FileList", "FileReader", "ProgressEvent"] }
// js-sys = "0.3"
// console_error_panic_hook = "0.1"

use js_sys;
use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{
    Blob, BlobPropertyBag, CanvasRenderingContext2d, Document, File, FileReader, HtmlAnchorElement,
    HtmlButtonElement, HtmlCanvasElement, HtmlInputElement, ImageData, KeyboardEvent, MouseEvent,
    ProgressEvent, Storage, Url,
};

const STORAGE_KEY: &str = "persistent_text";
const STORAGE_KEY_CPU: &str = "cpu_state";
const STORAGE_KEY_FB: &str = "framebuffer";
const WIDTH: u32 = 640;
const HEIGHT: u32 = 480;

// Memory map:
// 0x0000_0000 - 0x000F_FFFF: RAM (1MB - fits in localStorage when base64 encoded)
// 0x1000_0000 - 0x1004_BFFF: Framebuffer (640x480 = 307200 bytes, 8-bit indexed color)
// 0x1010_0000 - 0x1010_000F: UART registers (SiFive compatible)
const RAM_SIZE: usize = 1 * 1024 * 1024; // 1MB - safe for localStorage (~1.4MB base64)
const FB_START: u32 = 0x1000_0000;
const FB_SIZE: usize = (WIDTH * HEIGHT) as usize;
const UART_BASE: u32 = 0x1010_0000;

// UART register offsets (SiFive UART)
const UART_TXDATA: u32 = 0x00; // Transmit data register
const UART_RXDATA: u32 = 0x04; // Receive data register
const UART_TXCTRL: u32 = 0x08; // Transmit control register
const UART_RXCTRL: u32 = 0x0C; // Receive control register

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
        if let Some(byte) = self.rx_queue.pop_front() {
            byte as u32
        } else {
            0x8000_0000 // Bit 31 set = empty
        }
    }

    fn write_txdata(&mut self, value: u32) {
        let byte = (value & 0xFF) as u8;
        if byte == b'\n' {
            // Only log non-empty lines
            if !self.tx_buffer.is_empty() {
                web_sys::console::log_1(&format!("UART: {}", self.tx_buffer).into());
                self.tx_buffer.clear();
            }
        } else if byte.is_ascii() && !byte.is_ascii_control() {
            self.tx_buffer.push(byte as char);
        }
    }

    fn read_reg(&mut self, offset: u32) -> u32 {
        match offset {
            UART_RXDATA => self.read_rxdata(),
            UART_TXDATA => 0, // TX always ready
            UART_TXCTRL => 0,
            UART_RXCTRL => 0,
            _ => 0,
        }
    }

    fn write_reg(&mut self, offset: u32, value: u32) {
        match offset {
            UART_TXDATA => self.write_txdata(value),
            _ => {}
        }
    }
}

struct RiscVCpu {
    regs: [u32; 32],
    pc: u32,
    ram: Vec<u8>,
}

impl RiscVCpu {
    fn new() -> Self {
        let mut cpu = Self {
            regs: [0; 32],
            pc: 0,
            ram: vec![0; RAM_SIZE],
        };

        // Demo program: Read from UART, write each character to framebuffer
        cpu.load_program(&[
            // x1 = framebuffer base (0x10000000)
            0x10000137, // lui x2, 0x10000
            0x00010093, // addi x1, x2, 0
            // x2 = UART base (0x10100000)
            0x10100137, // lui x2, 0x10100
            // x3 = current write position (starts at 0)
            0x00000193, // addi x3, x0, 0
            // x4 = max position (640*480 = 307200 = 0x4B000)
            0x0004B237, // lui x4, 0x4B
            // MAIN_LOOP (PC = 0x28 = 40):
            // Poll UART RX - offset 4
            0x00412503, // lw x10, 4(x2)  # Read UART_RXDATA (address: 0x28)
            // Check bit 31 (empty flag)
            0x01F55593, // srli x11, x10, 31  # x11 = bit 31 (0x2C)
            0xFE0598E3, // bne x11, x0, MAIN_LOOP  # if empty (bit31=1), loop back (0x30)
            // Extract character (bits 7:0)
            0x0FF57513, // andi x10, x10, 0xFF (0x34)
            // Skip if null
            0xFE050AE3, // beq x10, x0, MAIN_LOOP  # if null, loop back (0x38)
            // Calculate framebuffer address: fb_base + position
            0x003086B3, // add x13, x1, x3 (0x3C)
            // Store character as pixel color
            0x00A68023, // sb x10, 0(x13) (0x40)
            // Increment position
            0x00118193, // addi x3, x3, 1 (0x44)
            // Wrap if at end
            0x00419463, // bne x3, x4, SKIP_WRAP  # (+8 bytes) (0x48)
            0x00000193, // addi x3, x0, 0  # Reset to 0 (0x4C)
            // SKIP_WRAP: (0x50)

            // Echo character back to UART TX - offset 0
            0x00A12023, // sw x10, 0(x2)  # Write UART_TXDATA (0x50)
            // Add newline after each char
            0x00A00513, // addi x10, x0, 10  # '\n' (0x54)
            0x00A12023, // sw x10, 0(x2) (0x58)
            // goto MAIN_LOOP
            0xFD1FF06F, // jal x0, -48  # back to 0x28 (0x5C)
        ]);

        cpu
    }

    fn save_state(&self, storage: &Storage) -> Result<(), JsValue> {
        let state = format!(
            r#"{{"pc":{},"regs":[{}]}}"#,
            self.pc,
            self.regs
                .iter()
                .map(|r| r.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        storage.set_item(STORAGE_KEY_CPU, &state)?;

        let ram_b64 = base64_encode(&self.ram);
        storage.set_item("cpu_ram", &ram_b64)?;

        Ok(())
    }

    fn load_state(&mut self, storage: &Storage) -> Result<bool, JsValue> {
        if let Ok(Some(state_str)) = storage.get_item(STORAGE_KEY_CPU) {
            if let Ok(state) = parse_cpu_state(&state_str) {
                self.pc = state.0;
                self.regs = state.1;

                if let Ok(Some(ram_b64)) = storage.get_item("cpu_ram") {
                    if let Some(ram) = base64_decode(&ram_b64) {
                        if ram.len() == RAM_SIZE {
                            self.ram = ram;
                            return Ok(true);
                        }
                    }
                }
            }
        }
        Ok(false)
    }

    fn load_program(&mut self, words: &[u32]) {
        for (i, &word) in words.iter().enumerate() {
            let addr = i * 4;
            self.ram[addr..addr + 4].copy_from_slice(&word.to_le_bytes());
        }
    }

    fn read_mem(&self, addr: u32, framebuffer: &[u8], uart: &mut Uart) -> u32 {
        if addr >= UART_BASE && addr < UART_BASE + 0x10 {
            uart.read_reg(addr - UART_BASE)
        } else if addr >= FB_START && addr < FB_START + FB_SIZE as u32 {
            let fb_offset = (addr - FB_START) as usize;
            if fb_offset < framebuffer.len() {
                return framebuffer[fb_offset] as u32;
            }
            0
        } else if (addr as usize) < RAM_SIZE - 3 {
            u32::from_le_bytes([
                self.ram[addr as usize],
                self.ram[addr as usize + 1],
                self.ram[addr as usize + 2],
                self.ram[addr as usize + 3],
            ])
        } else {
            0
        }
    }

    fn read_byte(&self, addr: u32, framebuffer: &[u8], uart: &mut Uart) -> u8 {
        if addr >= UART_BASE && addr < UART_BASE + 0x10 {
            (uart.read_reg(addr - UART_BASE) & 0xFF) as u8
        } else if addr >= FB_START && addr < FB_START + FB_SIZE as u32 {
            let fb_offset = (addr - FB_START) as usize;
            if fb_offset < framebuffer.len() {
                return framebuffer[fb_offset];
            }
            0
        } else if (addr as usize) < RAM_SIZE {
            self.ram[addr as usize]
        } else {
            0
        }
    }

    fn write_mem(&mut self, addr: u32, value: u32, framebuffer: &mut [u8], uart: &mut Uart) {
        if addr >= UART_BASE && addr < UART_BASE + 0x10 {
            uart.write_reg(addr - UART_BASE, value);
        } else if addr >= FB_START && addr < FB_START + FB_SIZE as u32 - 3 {
            let fb_offset = (addr - FB_START) as usize;
            if fb_offset + 3 < framebuffer.len() {
                framebuffer[fb_offset] = (value & 0xFF) as u8;
                framebuffer[fb_offset + 1] = ((value >> 8) & 0xFF) as u8;
                framebuffer[fb_offset + 2] = ((value >> 16) & 0xFF) as u8;
                framebuffer[fb_offset + 3] = ((value >> 24) & 0xFF) as u8;
            }
        } else if (addr as usize) < RAM_SIZE - 3 {
            self.ram[addr as usize..addr as usize + 4].copy_from_slice(&value.to_le_bytes());
        }
    }

    fn write_byte(&mut self, addr: u32, value: u8, framebuffer: &mut [u8], uart: &mut Uart) {
        if addr >= UART_BASE && addr < UART_BASE + 0x10 {
            uart.write_reg(addr - UART_BASE, value as u32);
        } else if addr >= FB_START && addr < FB_START + FB_SIZE as u32 {
            let fb_offset = (addr - FB_START) as usize;
            if fb_offset < framebuffer.len() {
                framebuffer[fb_offset] = value;
            }
        } else if (addr as usize) < RAM_SIZE {
            self.ram[addr as usize] = value;
        }
    }

    fn step(&mut self, framebuffer: &mut [u8], uart: &mut Uart) {
        if self.pc as usize >= RAM_SIZE - 3 {
            self.pc = 0;
            return;
        }

        let inst = self.read_mem(self.pc, framebuffer, uart);
        let opcode = inst & 0x7F;
        let rd = ((inst >> 7) & 0x1F) as usize;
        let funct3 = (inst >> 12) & 0x7;
        let rs1 = ((inst >> 15) & 0x1F) as usize;
        let rs2 = ((inst >> 20) & 0x1F) as usize;
        let funct7 = inst >> 25;

        self.pc += 4;

        match opcode {
            0x37 => {
                // LUI
                let imm = inst & 0xFFFFF000;
                if rd != 0 {
                    self.regs[rd] = imm;
                }
            }
            0x17 => {
                // AUIPC
                let imm = inst & 0xFFFFF000;
                if rd != 0 {
                    self.regs[rd] = self.pc.wrapping_sub(4).wrapping_add(imm);
                }
            }
            0x6F => {
                // JAL
                let imm = (((inst >> 31) << 20)
                    | (((inst >> 12) & 0xFF) << 12)
                    | (((inst >> 20) & 0x1) << 11)
                    | (((inst >> 21) & 0x3FF) << 1)) as i32;
                let offset = if imm & 0x100000 != 0 {
                    imm | 0xFFE00000u32 as i32
                } else {
                    imm
                };
                if rd != 0 {
                    self.regs[rd] = self.pc;
                }
                self.pc = self.pc.wrapping_sub(4).wrapping_add(offset as u32);
            }
            0x67 => {
                // JALR
                let imm = ((inst as i32) >> 20) as u32;
                let target = self.regs[rs1].wrapping_add(imm) & !1;
                if rd != 0 {
                    self.regs[rd] = self.pc;
                }
                self.pc = target;
            }
            0x63 => {
                // Branch
                let imm = (((inst >> 31) << 12)
                    | (((inst >> 7) & 0x1) << 11)
                    | (((inst >> 25) & 0x3F) << 5)
                    | (((inst >> 8) & 0xF) << 1)) as i32;
                let offset = if imm & 0x1000 != 0 {
                    imm | 0xFFFFE000u32 as i32
                } else {
                    imm
                };

                let branch = match funct3 {
                    0x0 => self.regs[rs1] == self.regs[rs2], // BEQ
                    0x1 => self.regs[rs1] != self.regs[rs2], // BNE
                    0x4 => (self.regs[rs1] as i32) < (self.regs[rs2] as i32), // BLT
                    0x5 => (self.regs[rs1] as i32) >= (self.regs[rs2] as i32), // BGE
                    0x6 => self.regs[rs1] < self.regs[rs2],  // BLTU
                    0x7 => self.regs[rs1] >= self.regs[rs2], // BGEU
                    _ => false,
                };

                if branch {
                    self.pc = self.pc.wrapping_sub(4).wrapping_add(offset as u32);
                }
            }
            0x03 => {
                // Load
                let imm = ((inst as i32) >> 20) as u32;
                let addr = self.regs[rs1].wrapping_add(imm);
                let value = match funct3 {
                    0x0 => (self.read_byte(addr, framebuffer, uart) as i8) as u32, // LB
                    0x1 => {
                        let b0 = self.read_byte(addr, framebuffer, uart) as u32;
                        let b1 = self.read_byte(addr + 1, framebuffer, uart) as u32;
                        (((b1 << 8) | b0) as i16) as u32 // LH
                    }
                    0x2 => self.read_mem(addr, framebuffer, uart), // LW
                    0x4 => self.read_byte(addr, framebuffer, uart) as u32, // LBU
                    0x5 => {
                        let b0 = self.read_byte(addr, framebuffer, uart) as u32;
                        let b1 = self.read_byte(addr + 1, framebuffer, uart) as u32;
                        (b1 << 8) | b0 // LHU
                    }
                    _ => 0,
                };
                if rd != 0 {
                    self.regs[rd] = value;
                }
            }
            0x23 => {
                // Store
                let imm = (((inst >> 25) & 0x7F) << 5) | ((inst >> 7) & 0x1F);
                let addr = self.regs[rs1].wrapping_add(imm);
                match funct3 {
                    0x0 => self.write_byte(addr, self.regs[rs2] as u8, framebuffer, uart), // SB
                    0x1 => {
                        self.write_byte(addr, self.regs[rs2] as u8, framebuffer, uart);
                        self.write_byte(addr + 1, (self.regs[rs2] >> 8) as u8, framebuffer, uart);
                    } // SH
                    0x2 => self.write_mem(addr, self.regs[rs2], framebuffer, uart),        // SW
                    _ => {}
                }
            }
            0x13 => {
                // I-type ALU
                let imm = ((inst as i32) >> 20) as u32;
                let result = match funct3 {
                    0x0 => self.regs[rs1].wrapping_add(imm), // ADDI
                    0x1 => self.regs[rs1] << (imm & 0x1F),   // SLLI
                    0x2 => {
                        if (self.regs[rs1] as i32) < (imm as i32) {
                            1
                        } else {
                            0
                        }
                    } // SLTI
                    0x3 => {
                        if self.regs[rs1] < imm {
                            1
                        } else {
                            0
                        }
                    } // SLTIU
                    0x4 => self.regs[rs1] ^ imm,             // XORI
                    0x5 => {
                        if funct7 == 0x20 {
                            ((self.regs[rs1] as i32) >> (imm & 0x1F)) as u32 // SRAI
                        } else {
                            self.regs[rs1] >> (imm & 0x1F) // SRLI
                        }
                    }
                    0x6 => self.regs[rs1] | imm, // ORI
                    0x7 => self.regs[rs1] & imm, // ANDI
                    _ => 0,
                };
                if rd != 0 {
                    self.regs[rd] = result;
                }
            }
            0x33 => {
                // R-type ALU and M extension
                let result = match (funct3, funct7) {
                    // RV32I ALU operations
                    (0x0, 0x00) => self.regs[rs1].wrapping_add(self.regs[rs2]), // ADD
                    (0x0, 0x20) => self.regs[rs1].wrapping_sub(self.regs[rs2]), // SUB
                    (0x1, 0x00) => self.regs[rs1] << (self.regs[rs2] & 0x1F),   // SLL
                    (0x2, 0x00) => {
                        if (self.regs[rs1] as i32) < (self.regs[rs2] as i32) {
                            1
                        } else {
                            0
                        }
                    } // SLT
                    (0x3, 0x00) => {
                        if self.regs[rs1] < self.regs[rs2] {
                            1
                        } else {
                            0
                        }
                    } // SLTU
                    (0x4, 0x00) => self.regs[rs1] ^ self.regs[rs2],             // XOR
                    (0x5, 0x00) => self.regs[rs1] >> (self.regs[rs2] & 0x1F),   // SRL
                    (0x5, 0x20) => ((self.regs[rs1] as i32) >> (self.regs[rs2] & 0x1F)) as u32, // SRA
                    (0x6, 0x00) => self.regs[rs1] | self.regs[rs2], // OR
                    (0x7, 0x00) => self.regs[rs1] & self.regs[rs2], // AND

                    // RV32M extension (multiply/divide)
                    (0x0, 0x01) => {
                        // MUL - lower 32 bits of rs1 * rs2
                        ((self.regs[rs1] as i32 as i64).wrapping_mul(self.regs[rs2] as i32 as i64)
                            & 0xFFFFFFFF) as u32
                    }
                    (0x1, 0x01) => {
                        // MULH - upper 32 bits of signed rs1 * signed rs2
                        ((self.regs[rs1] as i32 as i64).wrapping_mul(self.regs[rs2] as i32 as i64)
                            >> 32) as u32
                    }
                    (0x2, 0x01) => {
                        // MULHSU - upper 32 bits of signed rs1 * unsigned rs2
                        let a = self.regs[rs1] as i32 as i64;
                        let b = self.regs[rs2] as u64 as i64;
                        (a.wrapping_mul(b) >> 32) as u32
                    }
                    (0x3, 0x01) => {
                        // MULHU - upper 32 bits of unsigned rs1 * unsigned rs2
                        ((self.regs[rs1] as u64).wrapping_mul(self.regs[rs2] as u64) >> 32) as u32
                    }
                    (0x4, 0x01) => {
                        // DIV - signed divide rs1 / rs2
                        if self.regs[rs2] == 0 {
                            u32::MAX // Division by zero
                        } else if self.regs[rs1] == 0x80000000 && self.regs[rs2] == u32::MAX {
                            0x80000000 // Overflow case
                        } else {
                            ((self.regs[rs1] as i32).wrapping_div(self.regs[rs2] as i32)) as u32
                        }
                    }
                    (0x5, 0x01) => {
                        // DIVU - unsigned divide rs1 / rs2
                        if self.regs[rs2] == 0 {
                            u32::MAX
                        } else {
                            self.regs[rs1].wrapping_div(self.regs[rs2])
                        }
                    }
                    (0x6, 0x01) => {
                        // REM - signed remainder rs1 % rs2
                        if self.regs[rs2] == 0 {
                            self.regs[rs1] // Remainder by zero
                        } else if self.regs[rs1] == 0x80000000 && self.regs[rs2] == u32::MAX {
                            0 // Overflow case
                        } else {
                            ((self.regs[rs1] as i32).wrapping_rem(self.regs[rs2] as i32)) as u32
                        }
                    }
                    (0x7, 0x01) => {
                        // REMU - unsigned remainder rs1 % rs2
                        if self.regs[rs2] == 0 {
                            self.regs[rs1]
                        } else {
                            self.regs[rs1].wrapping_rem(self.regs[rs2])
                        }
                    }
                    _ => 0,
                };
                if rd != 0 {
                    self.regs[rd] = result;
                }
            }
            _ => {}
        }

        self.regs[0] = 0;
    }
}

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
        let mut framebuffer = vec![0; FB_SIZE];

        let loaded = cpu.load_state(&storage).unwrap_or(false);
        if loaded {
            if let Ok(Some(fb_b64)) = storage.get_item(STORAGE_KEY_FB) {
                if let Some(fb) = base64_decode(&fb_b64) {
                    if fb.len() == FB_SIZE {
                        framebuffer = fb;
                    }
                }
            }
        }

        Self {
            ctx,
            framebuffer,
            framebuffer_rgba: vec![0; (WIDTH * HEIGHT * 4) as usize],
            cpu,
            uart: Uart::new(),
            keys_pressed: HashSet::new(),
            last_render: 0.0,
            last_save: 0.0,
            storage,
        }
    }

    fn handle_keypress(&mut self, key: &str) {
        // Send ASCII characters to UART
        if key.len() == 1 {
            if let Some(c) = key.chars().next() {
                self.uart.push_char(c);
            }
        } else if key == "Enter" {
            self.uart.push_char('\n');
        }
    }

    fn update(&mut self, now: f64) -> Result<(), JsValue> {
        const BATCH_SIZE: u32 = 10000;
        const RENDER_INTERVAL_MS: f64 = 16.67;
        const SAVE_INTERVAL_MS: f64 = 1000.0;

        for _ in 0..BATCH_SIZE {
            self.cpu.step(&mut self.framebuffer, &mut self.uart);
        }

        if now - self.last_render >= RENDER_INTERVAL_MS {
            // Convert 8-bit indexed to RGBA
            for i in 0..FB_SIZE {
                let color = self.framebuffer[i];
                let rgba_offset = i * 4;

                // RGB332 format: RRRGGGBB
                let r = ((color >> 5) & 0x07) * 36; // 3 bits -> 0-252
                let g = ((color >> 2) & 0x07) * 36; // 3 bits -> 0-252
                let b = (color & 0x03) * 85; // 2 bits -> 0-255

                self.framebuffer_rgba[rgba_offset] = r;
                self.framebuffer_rgba[rgba_offset + 1] = g;
                self.framebuffer_rgba[rgba_offset + 2] = b;
                self.framebuffer_rgba[rgba_offset + 3] = 255;
            }

            let image_data = ImageData::new_with_u8_clamped_array_and_sh(
                wasm_bindgen::Clamped(&self.framebuffer_rgba),
                WIDTH,
                HEIGHT,
            )?;

            self.ctx.put_image_data(&image_data, 0.0, 0.0)?;
            self.last_render = now;
        }

        if now - self.last_save >= SAVE_INTERVAL_MS {
            self.save_state()?;
            self.last_save = now;
        }

        Ok(())
    }

    fn save_state(&mut self) -> Result<(), JsValue> {
        // Try to save, but don't crash if quota exceeded
        let _ = self.cpu.save_state(&self.storage);
        let _ = self
            .storage
            .set_item(STORAGE_KEY_FB, &base64_encode(&self.framebuffer));
        Ok(())
    }

    fn export_state(&self) -> Vec<u8> {
        // Create binary snapshot: [PC(4)][Regs(128)][RAM(1MB)][FB(307200)]
        let mut data = Vec::new();

        // PC (4 bytes)
        data.extend_from_slice(&self.cpu.pc.to_le_bytes());

        // Registers (32 * 4 = 128 bytes)
        for reg in &self.cpu.regs {
            data.extend_from_slice(&reg.to_le_bytes());
        }

        // RAM (1MB)
        data.extend_from_slice(&self.cpu.ram);

        // Framebuffer (307200 bytes)
        data.extend_from_slice(&self.framebuffer);

        data
    }

    fn import_state(&mut self, data: &[u8]) -> Result<(), String> {
        let expected_size = 4 + 128 + RAM_SIZE + FB_SIZE;
        if data.len() != expected_size {
            return Err(format!(
                "Invalid state file size: {} (expected {})",
                data.len(),
                expected_size
            ));
        }

        let mut offset = 0;

        // Read PC
        self.cpu.pc = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
        offset += 4;

        // Read registers
        for i in 0..32 {
            self.cpu.regs[i] = u32::from_le_bytes([
                data[offset],
                data[offset + 1],
                data[offset + 2],
                data[offset + 3],
            ]);
            offset += 4;
        }

        // Read RAM
        self.cpu
            .ram
            .copy_from_slice(&data[offset..offset + RAM_SIZE]);
        offset += RAM_SIZE;

        // Read framebuffer
        self.framebuffer
            .copy_from_slice(&data[offset..offset + FB_SIZE]);

        Ok(())
    }

    fn reset_state(&mut self) {
        self.cpu = RiscVCpu::new();
        self.framebuffer = vec![0; FB_SIZE];
        self.uart = Uart::new();
        // Clear localStorage too
        let _ = self.storage.remove_item(STORAGE_KEY_CPU);
        let _ = self.storage.remove_item("cpu_ram");
        let _ = self.storage.remove_item(STORAGE_KEY_FB);
    }
}

#[wasm_bindgen(start)]
pub fn main() -> Result<(), JsValue> {
    console_error_panic_hook::set_once();

    let window = web_sys::window().expect("no window");
    let document = window.document().expect("no document");
    let storage = window.local_storage()?.expect("no localStorage");

    setup_app(&document, &storage, &window)?;

    Ok(())
}

fn setup_app(
    document: &Document,
    storage: &Storage,
    window: &web_sys::Window,
) -> Result<(), JsValue> {
    let body = document.body().expect("no body");

    // Controls container
    let controls = document.create_element("div")?;
    controls.set_id("controls");

    // Download button
    let download_btn = document
        .create_element("button")?
        .dyn_into::<HtmlButtonElement>()?;
    download_btn.set_text_content(Some("💾 Download State"));
    download_btn.set_id("download-btn");

    // Upload button (actually a file input)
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

    // Reset button
    let reset_btn = document
        .create_element("button")?
        .dyn_into::<HtmlButtonElement>()?;
    reset_btn.set_text_content(Some("🔄 Reset"));
    reset_btn.set_id("reset-btn");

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
    input.set_placeholder("Type here - characters sent to UART...");
    input.set_id("text-input");

    if let Ok(Some(saved)) = storage.get_item(STORAGE_KEY) {
        input.set_value(&saved);
    }

    let storage_clone = storage.clone();
    let closure = Closure::wrap(Box::new(move |e: web_sys::Event| {
        if let Some(target) = e.target() {
            let input: HtmlInputElement = target.dyn_into().unwrap();
            let value = input.value();
            let _ = storage_clone.set_item(STORAGE_KEY, &value);
        }
    }) as Box<dyn FnMut(_)>);

    input.add_event_listener_with_callback("input", closure.as_ref().unchecked_ref())?;
    closure.forget();

    body.append_child(&input)?;

    let style = document.create_element("style")?;
    style.set_text_content(Some(
        "body { font-family: monospace; padding: 20px; background: #0a0a0a; color: #0f0; }
         #controls { margin-bottom: 20px; display: flex; gap: 10px; }
         button, .button { 
             padding: 10px 20px; 
             font-size: 14px; 
             border: 2px solid #0f0;
             border-radius: 4px;
             background: #001100;
             color: #0f0;
             cursor: pointer;
             font-family: monospace;
         }
         button:hover, .button:hover { background: #002200; border-color: #0ff; }
         #upload-input { display: none; }
         #pixel-canvas { 
             display: block; 
             border: 2px solid #0f0; 
             margin-bottom: 20px;
             image-rendering: pixelated;
             image-rendering: crisp-edges;
         }
         #text-input { 
             padding: 10px; 
             font-size: 14px; 
             width: 620px; 
             border: 2px solid #0f0;
             border-radius: 4px;
             background: #001100;
             color: #0f0;
             font-family: monospace;
         }
         #text-input:focus { outline: none; border-color: #0ff; }",
    ));

    document.head().unwrap().append_child(&style)?;

    let app = Rc::new(RefCell::new(App::new(ctx, storage.clone())));

    // Download button handler
    {
        let app_clone = app.clone();
        let document_clone = document.clone();
        let download_closure = Closure::wrap(Box::new(move || {
            let data = app_clone.borrow().export_state();
            let array = js_sys::Uint8Array::from(&data[..]);
            let blob_parts = js_sys::Array::new();
            blob_parts.push(&array);

            let mut props = BlobPropertyBag::new();
            props.type_("application/octet-stream");

            if let Ok(blob) = Blob::new_with_u8_array_sequence_and_options(&blob_parts, &props) {
                if let Ok(url) = Url::create_object_url_with_blob(&blob) {
                    let a = document_clone
                        .create_element("a")
                        .unwrap()
                        .dyn_into::<HtmlAnchorElement>()
                        .unwrap();
                    a.set_href(&url);
                    a.set_download("riscv_state.riscv");
                    a.click();
                    Url::revoke_object_url(&url).unwrap();
                }
            }
        }) as Box<dyn FnMut()>);

        download_btn
            .add_event_listener_with_callback("click", download_closure.as_ref().unchecked_ref())?;
        download_closure.forget();
    }

    // Upload handler
    {
        let app_clone = app.clone();
        let upload_closure = Closure::wrap(Box::new(move |e: web_sys::Event| {
            if let Some(target) = e.target() {
                if let Ok(input) = target.dyn_into::<HtmlInputElement>() {
                    if let Some(files) = input.files() {
                        if let Some(file) = files.get(0) {
                            let reader = FileReader::new().unwrap();
                            let app_clone2 = app_clone.clone();

                            let onload = Closure::wrap(Box::new(move |e: ProgressEvent| {
                                if let Some(target) = e.target() {
                                    if let Ok(reader) = target.dyn_into::<FileReader>() {
                                        if let Ok(result) = reader.result() {
                                            if let Ok(array_buffer) =
                                                result.dyn_into::<js_sys::ArrayBuffer>()
                                            {
                                                let array = js_sys::Uint8Array::new(&array_buffer);
                                                let data = array.to_vec();

                                                if let Err(e) =
                                                    app_clone2.borrow_mut().import_state(&data)
                                                {
                                                    web_sys::console::error_1(
                                                        &format!("Import failed: {}", e).into(),
                                                    );
                                                } else {
                                                    web_sys::console::log_1(
                                                        &"State loaded successfully!".into(),
                                                    );
                                                }
                                            }
                                        }
                                    }
                                }
                            })
                                as Box<dyn FnMut(_)>);

                            reader.set_onload(Some(onload.as_ref().unchecked_ref()));
                            onload.forget();
                            reader.read_as_array_buffer(&file).unwrap();
                        }
                    }
                }
            }
        }) as Box<dyn FnMut(_)>);

        upload_input
            .add_event_listener_with_callback("change", upload_closure.as_ref().unchecked_ref())?;
        upload_closure.forget();
    }

    // Reset button handler
    {
        let app_clone = app.clone();
        let reset_closure = Closure::wrap(Box::new(move || {
            if web_sys::window()
                .unwrap()
                .confirm_with_message("Reset all state? This cannot be undone.")
                .unwrap()
            {
                app_clone.borrow_mut().reset_state();
                web_sys::console::log_1(&"State reset!".into());
            }
        }) as Box<dyn FnMut()>);

        reset_btn
            .add_event_listener_with_callback("click", reset_closure.as_ref().unchecked_ref())?;
        reset_closure.forget();
    }

    setup_keyboard_events(document, app.clone())?;

    start_animation_loop(window.clone(), app)?;

    Ok(())
}

fn setup_keyboard_events(document: &Document, app: Rc<RefCell<App>>) -> Result<(), JsValue> {
    let app_clone = app.clone();
    let keydown = Closure::wrap(Box::new(move |e: KeyboardEvent| {
        let key = e.key();
        app_clone.borrow_mut().keys_pressed.insert(key.clone());
        app_clone.borrow_mut().handle_keypress(&key);
    }) as Box<dyn FnMut(_)>);

    document.add_event_listener_with_callback("keydown", keydown.as_ref().unchecked_ref())?;
    keydown.forget();

    let app_clone = app.clone();
    let keyup = Closure::wrap(Box::new(move |e: KeyboardEvent| {
        let key = e.key();
        app_clone.borrow_mut().keys_pressed.remove(&key);
    }) as Box<dyn FnMut(_)>);

    document.add_event_listener_with_callback("keyup", keyup.as_ref().unchecked_ref())?;
    keyup.forget();

    Ok(())
}

fn start_animation_loop(window: web_sys::Window, app: Rc<RefCell<App>>) -> Result<(), JsValue> {
    let f = Rc::new(RefCell::new(None::<Closure<dyn FnMut(f64)>>));
    let g = f.clone();

    let window_clone = window.clone();
    *g.borrow_mut() = Some(Closure::wrap(Box::new(move |now: f64| {
        app.borrow_mut().update(now).unwrap();

        window_clone
            .request_animation_frame(f.borrow().as_ref().unwrap().as_ref().unchecked_ref())
            .unwrap();
    }) as Box<dyn FnMut(f64)>));

    window.request_animation_frame(g.borrow().as_ref().unwrap().as_ref().unchecked_ref())?;

    Ok(())
}

fn base64_encode(data: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::new();

    for chunk in data.chunks(3) {
        let b1 = chunk[0];
        let b2 = chunk.get(1).copied().unwrap_or(0);
        let b3 = chunk.get(2).copied().unwrap_or(0);

        result.push(CHARS[(b1 >> 2) as usize] as char);
        result.push(CHARS[(((b1 & 0x03) << 4) | (b2 >> 4)) as usize] as char);
        result.push(if chunk.len() > 1 {
            CHARS[(((b2 & 0x0F) << 2) | (b3 >> 6)) as usize] as char
        } else {
            '='
        });
        result.push(if chunk.len() > 2 {
            CHARS[(b3 & 0x3F) as usize] as char
        } else {
            '='
        });
    }

    result
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut result = Vec::new();
    let bytes: Vec<u8> = s
        .bytes()
        .filter(|&b| b != b'=' && b != b'\n' && b != b'\r' && b != b' ')
        .collect();

    for chunk in bytes.chunks(4) {
        if chunk.len() < 2 {
            break;
        }

        let b1 = decode_char(chunk[0])?;
        let b2 = decode_char(chunk[1])?;
        let b3 = chunk.get(2).and_then(|&c| decode_char(c));
        let b4 = chunk.get(3).and_then(|&c| decode_char(c));

        result.push((b1 << 2) | (b2 >> 4));
        if let Some(b3) = b3 {
            result.push((b2 << 4) | (b3 >> 2));
            if let Some(b4) = b4 {
                result.push((b3 << 6) | b4);
            }
        }
    }

    Some(result)
}

fn decode_char(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn parse_cpu_state(s: &str) -> Result<(u32, [u32; 32]), ()> {
    let s = s.trim();
    if !s.starts_with('{') || !s.ends_with('}') {
        return Err(());
    }

    let mut pc = 0u32;
    let mut regs = [0u32; 32];

    if let Some(pc_start) = s.find(r#""pc":"#) {
        let pc_str = &s[pc_start + 5..];
        if let Some(pc_end) = pc_str.find(',') {
            if let Ok(p) = pc_str[..pc_end].parse::<u32>() {
                pc = p;
            }
        }
    }

    if let Some(regs_start) = s.find(r#""regs":["#) {
        let regs_str = &s[regs_start + 8..];
        if let Some(regs_end) = regs_str.find(']') {
            let reg_values: Vec<&str> = regs_str[..regs_end].split(',').collect();
            for (i, val) in reg_values.iter().enumerate().take(32) {
                if let Ok(r) = val.trim().parse::<u32>() {
                    regs[i] = r;
                }
            }
        }
    }

    Ok((pc, regs))
}
