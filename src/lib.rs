// Cargo.toml dependencies:
// [dependencies]
// wasm-bindgen = "0.2"
// web-sys = { version = "0.3", features = ["Document", "Element", "HtmlInputElement", "HtmlHeadElement", "HtmlCanvasElement", "CanvasRenderingContext2d", "ImageData", "Window", "Storage", "Event", "EventTarget", "KeyboardEvent", "MouseEvent"] }
// console_error_panic_hook = "0.1"

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use wasm_bindgen::prelude::*;
use web_sys::{
    CanvasRenderingContext2d, Document, HtmlCanvasElement, HtmlInputElement, ImageData,
    KeyboardEvent, MouseEvent, Storage,
};

const STORAGE_KEY: &str = "persistent_text";
const WIDTH: u32 = 160; // Smaller for demo
const HEIGHT: u32 = 120;

// Memory map:
// 0x0000_0000 - 0x0000_3FFF: RAM (16KB)
// 0x1000_0000 - 0x1000_4AFF: Framebuffer (160x120x4 = 76800 bytes)
const RAM_SIZE: usize = 16384;
const FB_START: u32 = 0x1000_0000;
const FB_SIZE: usize = (WIDTH * HEIGHT * 4) as usize;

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

        // Load demo program (draws animated pattern)
        cpu.load_program(&[
            // x1 = framebuffer base (0x1000_0000)
            0x10000137, // lui x2, 0x10000
            0x00010093, // addi x1, x2, 0
            // x3 = frame counter (starts at 0)
            0x00000193, // addi x3, x0, 0
            // LOOP: x4 = pixel index (0 to WIDTH*HEIGHT)
            0x00000213, // addi x4, x0, 0
            // x5 = max pixels (WIDTH * HEIGHT = 19200)
            0x00004B37, // lui x6, 0x4B00 (gives us 19200 when shifted)
            0x00030293, // addi x5, x6, 0
            // PIXEL_LOOP:
            // Calculate color based on position and frame
            // red = (x4 & 0xFF) + x3
            0x0FF27393, // andi x7, x4, 0xFF
            0x003383B3, // add x7, x7, x3
            // green = ((x4 >> 4) & 0xFF)
            0x00425413, // srli x8, x4, 4
            0x0FF47413, // andi x8, x8, 0xFF
            // blue = ((x4 >> 8) & 0xFF)
            0x00825493, // srli x9, x4, 8
            0x0FF4F493, // andi x9, x9, 0xFF
            // Calculate framebuffer address: fb_base + (pixel * 4)
            0x00221513, // slli x10, x4, 2
            0x00A08533, // add x10, x1, x10
            // Store RGBA bytes
            0x00750023, // sb x7, 0(x10)   # R
            0x00850123, // sb x8, 1(x10)   # G
            0x009501A3, // sb x9, 2(x10)   # B
            0x0FF00713, // addi x14, x0, 255
            0x00E50223, // sb x14, 3(x10)  # A = 255
            // x4++
            0x00120213, // addi x4, x4, 1
            // if (x4 < max_pixels) goto PIXEL_LOOP
            0xFE524CE3, // blt x4, x5, PIXEL_LOOP (-28 bytes)
            // x3++ (increment frame counter)
            0x00118193, // addi x3, x3, 1
            // goto LOOP
            0xFC5FF06F, // jal x0, LOOP (-60 bytes)
        ]);

        cpu
    }

    fn load_program(&mut self, words: &[u32]) {
        for (i, &word) in words.iter().enumerate() {
            let addr = i * 4;
            self.ram[addr..addr + 4].copy_from_slice(&word.to_le_bytes());
        }
    }

    fn read_mem(&self, addr: u32, framebuffer: &[u8]) -> u32 {
        if addr >= FB_START && addr < FB_START + FB_SIZE as u32 {
            let fb_offset = (addr - FB_START) as usize;
            if fb_offset < framebuffer.len() {
                return framebuffer[fb_offset] as u32;
            }
        } else if (addr as usize) < RAM_SIZE - 3 {
            return u32::from_le_bytes([
                self.ram[addr as usize],
                self.ram[addr as usize + 1],
                self.ram[addr as usize + 2],
                self.ram[addr as usize + 3],
            ]);
        }
        0
    }

    fn read_byte(&self, addr: u32, framebuffer: &[u8]) -> u8 {
        if addr >= FB_START && addr < FB_START + FB_SIZE as u32 {
            let fb_offset = (addr - FB_START) as usize;
            if fb_offset < framebuffer.len() {
                return framebuffer[fb_offset];
            }
        } else if (addr as usize) < RAM_SIZE {
            return self.ram[addr as usize];
        }
        0
    }

    fn write_mem(&mut self, addr: u32, value: u32, framebuffer: &mut [u8]) {
        if addr >= FB_START && addr < FB_START + FB_SIZE as u32 - 3 {
            let fb_offset = (addr - FB_START) as usize;
            if fb_offset + 3 < framebuffer.len() {
                framebuffer[fb_offset..fb_offset + 4].copy_from_slice(&value.to_le_bytes());
            }
        } else if (addr as usize) < RAM_SIZE - 3 {
            self.ram[addr as usize..addr as usize + 4].copy_from_slice(&value.to_le_bytes());
        }
    }

    fn write_byte(&mut self, addr: u32, value: u8, framebuffer: &mut [u8]) {
        if addr >= FB_START && addr < FB_START + FB_SIZE as u32 {
            let fb_offset = (addr - FB_START) as usize;
            if fb_offset < framebuffer.len() {
                framebuffer[fb_offset] = value;
            }
        } else if (addr as usize) < RAM_SIZE {
            self.ram[addr as usize] = value;
        }
    }

    fn step(&mut self, framebuffer: &mut [u8]) {
        if self.pc as usize >= RAM_SIZE - 3 {
            self.pc = 0;
            return;
        }

        let inst = self.read_mem(self.pc, framebuffer);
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
                let imm = (
                    ((inst >> 31) << 20) | // imm[20]
                    (((inst >> 12) & 0xFF) << 12) | // imm[19:12]
                    (((inst >> 20) & 0x1) << 11) | // imm[11]
                    (((inst >> 21) & 0x3FF) << 1)
                    // imm[10:1]
                ) as i32;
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
                    0x0 => (self.read_byte(addr, framebuffer) as i8) as u32, // LB
                    0x1 => unimplemented!(),                                 // LH
                    0x2 => self.read_mem(addr, framebuffer),                 // LW
                    0x4 => self.read_byte(addr, framebuffer) as u32,         // LBU
                    0x5 => unimplemented!(),                                 // LHU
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
                    0x0 => self.write_byte(addr, self.regs[rs2] as u8, framebuffer), // SB
                    0x1 => unimplemented!(),                                         // SH
                    0x2 => self.write_mem(addr, self.regs[rs2], framebuffer),        // SW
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
                // R-type ALU
                let result = match (funct3, funct7) {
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
                    _ => 0,
                };
                if rd != 0 {
                    self.regs[rd] = result;
                }
            }
            _ => {} // Unknown instruction
        }

        self.regs[0] = 0; // x0 is always 0
    }
}

struct App {
    ctx: CanvasRenderingContext2d,
    framebuffer: Vec<u8>,
    cpu: RiscVCpu,
    keys_pressed: HashSet<String>,
    last_render: f64,
}

impl App {
    fn new(ctx: CanvasRenderingContext2d) -> Self {
        Self {
            ctx,
            framebuffer: vec![0; FB_SIZE],
            cpu: RiscVCpu::new(),
            keys_pressed: HashSet::new(),
            last_render: 0.0,
        }
    }

    fn update(&mut self, now: f64) -> Result<(), JsValue> {
        // Run CPU as fast as possible until it's time to render
        // Execute in batches to avoid blocking too long
        const BATCH_SIZE: u32 = 10000;
        const RENDER_INTERVAL_MS: f64 = 16.67; // ~60 FPS

        // Execute many instructions between frames
        for _ in 0..BATCH_SIZE {
            self.cpu.step(&mut self.framebuffer);
        }

        // Only update display every ~16ms
        if now - self.last_render >= RENDER_INTERVAL_MS {
            let image_data = ImageData::new_with_u8_clamped_array_and_sh(
                wasm_bindgen::Clamped(&self.framebuffer),
                WIDTH,
                HEIGHT,
            )?;

            self.ctx.put_image_data(&image_data, 0.0, 0.0)?;
            self.last_render = now;
        }

        Ok(())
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

    // Create canvas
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

    // Disable image smoothing for crisp pixels
    ctx.set_image_smoothing_enabled(false);

    body.append_child(&canvas)?;

    // Create input field
    let input = document
        .create_element("input")?
        .dyn_into::<HtmlInputElement>()?;
    input.set_type("text");
    input.set_placeholder("RISC-V RV32I Emulator Running...");
    input.set_id("text-input");

    // Load saved value
    if let Ok(Some(saved)) = storage.get_item(STORAGE_KEY) {
        input.set_value(&saved);
    }

    // Save on input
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

    // Add styles
    let style = document.create_element("style")?;
    style.set_text_content(Some(
        "body { font-family: system-ui; padding: 20px; background: #1a1a1a; }
         #pixel-canvas { 
             display: block; 
             border: 2px solid #555; 
             margin-bottom: 20px;
             image-rendering: pixelated;
             image-rendering: crisp-edges;
             width: 640px;
             height: 480px;
         }
         #text-input { 
             padding: 10px; 
             font-size: 14px; 
             width: 620px; 
             border: 2px solid #555;
             border-radius: 4px;
             background: #333;
             color: #fff;
         }
         #text-input:focus { outline: none; border-color: #4CAF50; }",
    ));

    document.head().unwrap().append_child(&style)?;

    // Start animation loop
    let app = Rc::new(RefCell::new(App::new(ctx)));

    // Setup keyboard events
    setup_keyboard_events(document, app.clone())?;

    start_animation_loop(window.clone(), app)?;

    Ok(())
}

fn setup_keyboard_events(document: &Document, app: Rc<RefCell<App>>) -> Result<(), JsValue> {
    // Keydown
    let app_clone = app.clone();
    let keydown = Closure::wrap(Box::new(move |e: KeyboardEvent| {
        let key = e.key();
        app_clone.borrow_mut().keys_pressed.insert(key);
    }) as Box<dyn FnMut(_)>);

    document.add_event_listener_with_callback("keydown", keydown.as_ref().unchecked_ref())?;
    keydown.forget();

    // Keyup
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

        // Request next frame immediately - run as fast as possible
        window_clone
            .request_animation_frame(f.borrow().as_ref().unwrap().as_ref().unchecked_ref())
            .unwrap();
    }) as Box<dyn FnMut(f64)>));

    window.request_animation_frame(g.borrow().as_ref().unwrap().as_ref().unchecked_ref())?;

    Ok(())
}
