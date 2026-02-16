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
const WIDTH: u32 = 600;
const HEIGHT: u32 = 400;

struct App {
    ctx: CanvasRenderingContext2d,
    frame: u32,
    keys_pressed: HashSet<String>,
    mouse_x: i32,
    mouse_y: i32,
    mouse_buttons: u16,
}

impl App {
    fn new(ctx: CanvasRenderingContext2d) -> Self {
        Self {
            ctx,
            frame: 0,
            keys_pressed: HashSet::new(),
            mouse_x: 0,
            mouse_y: 0,
            mouse_buttons: 0,
        }
    }

    fn render(&mut self) -> Result<(), JsValue> {
        let mut data = vec![0u8; (WIDTH * HEIGHT * 4) as usize];

        // Example: Change colors based on input
        let red_shift = if self.keys_pressed.contains("ArrowLeft") {
            128
        } else {
            0
        };
        let green_shift = if self.keys_pressed.contains("ArrowRight") {
            128
        } else {
            0
        };
        let blue_shift = if self.mouse_buttons & 1 != 0 { 128 } else { 0 }; // Left mouse button

        let time = self.frame as f32 * 0.02;

        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let i = ((y * WIDTH + x) * 4) as usize;

                let fx = x as f32 / WIDTH as f32;
                let fy = y as f32 / HEIGHT as f32;

                // Draw a cursor at mouse position
                let dx = x as i32 - self.mouse_x;
                let dy = y as i32 - self.mouse_y;
                let dist_sq = dx * dx + dy * dy;
                let is_cursor = dist_sq < 100; // 10 pixel radius

                if is_cursor {
                    data[i] = 255;
                    data[i + 1] = 255;
                    data[i + 2] = 255;
                } else {
                    data[i] = ((fx * 255.0 + time.sin() * 128.0) as u8).wrapping_add(red_shift);
                    data[i + 1] =
                        ((fy * 255.0 + (time * 1.3).cos() * 128.0) as u8).wrapping_add(green_shift);
                    data[i + 2] = (((time * 0.7).sin() * 128.0) as u8).wrapping_add(blue_shift);
                }
                data[i + 3] = 255;
            }
        }

        let image_data = ImageData::new_with_u8_clamped_array_and_sh(
            wasm_bindgen::Clamped(&data),
            WIDTH,
            HEIGHT,
        )?;

        self.ctx.put_image_data(&image_data, 0.0, 0.0)?;
        self.frame += 1;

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

    body.append_child(&canvas)?;

    // Create input field
    let input = document
        .create_element("input")?
        .dyn_into::<HtmlInputElement>()?;
    input.set_type("text");
    input.set_placeholder("Type something...");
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
        "body { font-family: system-ui; padding: 20px; background: #222; }
         #pixel-canvas { 
             display: block; 
             border: 2px solid #555; 
             margin-bottom: 20px;
             cursor: crosshair;
         }
         #text-input { 
             padding: 10px; 
             font-size: 16px; 
             width: 300px; 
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

    // Setup mouse events
    setup_mouse_events(&canvas, app.clone())?;

    start_animation_loop(window.clone(), app)?;

    Ok(())
}

fn setup_keyboard_events(document: &Document, app: Rc<RefCell<App>>) -> Result<(), JsValue> {
    // Keydown
    let app_clone = app.clone();
    let keydown = Closure::wrap(Box::new(move |e: KeyboardEvent| {
        e.prevent_default(); // Prevent scrolling, etc.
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

fn setup_mouse_events(canvas: &HtmlCanvasElement, app: Rc<RefCell<App>>) -> Result<(), JsValue> {
    // Mouse move
    let app_clone = app.clone();
    let mousemove = Closure::wrap(Box::new(move |e: MouseEvent| {
        let mut app = app_clone.borrow_mut();
        app.mouse_x = e.offset_x();
        app.mouse_y = e.offset_y();
    }) as Box<dyn FnMut(_)>);

    canvas.add_event_listener_with_callback("mousemove", mousemove.as_ref().unchecked_ref())?;
    mousemove.forget();

    // Mouse down
    let app_clone = app.clone();
    let mousedown = Closure::wrap(Box::new(move |e: MouseEvent| {
        app_clone.borrow_mut().mouse_buttons = e.buttons();
    }) as Box<dyn FnMut(_)>);

    canvas.add_event_listener_with_callback("mousedown", mousedown.as_ref().unchecked_ref())?;
    mousedown.forget();

    // Mouse up
    let app_clone = app.clone();
    let mouseup = Closure::wrap(Box::new(move |e: MouseEvent| {
        app_clone.borrow_mut().mouse_buttons = e.buttons();
    }) as Box<dyn FnMut(_)>);

    canvas.add_event_listener_with_callback("mouseup", mouseup.as_ref().unchecked_ref())?;
    mouseup.forget();

    Ok(())
}

fn start_animation_loop(window: web_sys::Window, app: Rc<RefCell<App>>) -> Result<(), JsValue> {
    let f = Rc::new(RefCell::new(None::<Closure<dyn FnMut()>>));
    let g = f.clone();

    let window_clone = window.clone();
    *g.borrow_mut() = Some(Closure::wrap(Box::new(move || {
        app.borrow_mut().render().unwrap();

        // Request next frame
        window_clone
            .request_animation_frame(f.borrow().as_ref().unwrap().as_ref().unchecked_ref())
            .unwrap();
    }) as Box<dyn FnMut()>));

    window.request_animation_frame(g.borrow().as_ref().unwrap().as_ref().unchecked_ref())?;

    Ok(())
}
