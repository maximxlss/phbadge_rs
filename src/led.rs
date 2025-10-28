use std::{
    sync::{Arc, Mutex},
    thread::{self, sleep},
    time::Duration,
};

use esp_idf_svc::{
    hal::{
        gpio::OutputPin,
        task::{self},
    },
    sys::EspError,
};

use zerocopy_derive::{Immutable, IntoBytes};

use crate::{
    rmt::{RmtBytesEncoder, RmtTxChannel},
    utils::SyncBool,
};

#[derive(Default, Debug, Clone, Copy, IntoBytes, Immutable)]
#[repr(C)] // DO NOT CHANGE LAYOUT, special for ws2812
pub struct Rgb {
    pub g: u8,
    pub r: u8,
    pub b: u8,
}

impl Rgb {
    pub fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Converts hue, saturation, value to RGB
    pub fn from_hsv(h: u8, s: u8, v: u8) -> Self {
        let s = s as f64 / 255.0;
        let v = v as f64 / 255.0;
        let c = s * v;
        let x = c * (1.0 - (((h as f64 / 42.5) % 2.0) - 1.0).abs());
        let m = v - c;
        let (r, g, b) = match h {
            0..=42 => (c, x, 0.0),
            43..=85 => (x, c, 0.0),
            86..=127 => (0.0, c, x),
            128..=170 => (0.0, x, c),
            171..=212 => (x, 0.0, c),
            _ => (c, 0.0, x),
        };
        Self {
            r: ((r + m) * 255.0) as u8,
            g: ((g + m) * 255.0) as u8,
            b: ((b + m) * 255.0) as u8,
        }
    }

    pub fn red() -> Self {
        Self { r: 255, b: 0, g: 0 }
    }
}

pub struct Ws2812RmtDriver {
    channel: RmtTxChannel,
    encoder: RmtBytesEncoder,
}

impl Ws2812RmtDriver {
    #[inline]
    pub fn new(pin: impl OutputPin) -> Result<Self, EspError> {
        // TODO: implement https://github.com/espressif/esp-idf/blob/master/examples/peripherals/rmt/led_strip/main/led_strip_encoder.c fully to actually send the reset code
        let resolution_hz = 20000000;

        let channel = RmtTxChannel::new(pin, resolution_hz)?;

        let bit0 = channel
            .new_high_low_symb(Duration::from_nanos(350), Duration::from_nanos(800))
            .unwrap();
        let bit1 = channel
            .new_high_low_symb(Duration::from_nanos(700), Duration::from_nanos(600))
            .unwrap();

        let encoder = RmtBytesEncoder::new(bit0, bit1, true)?;

        Ok(Self { channel, encoder })
    }

    #[inline]
    pub async fn transmit(&mut self, buffer: &[Rgb]) -> Result<(), EspError> {
        self.channel.transmit(&self.encoder, buffer).await
    }
}

pub trait LedDisplay: Send {
    fn display(&mut self, buf: &mut [[Rgb; 10]; 10]) -> Result<(), EspError>;
    fn priority(&mut self) -> i32;
    fn should_be_deleted(&mut self) -> bool;
}

pub struct LedDisplayClosure<F>
where
    F: FnMut(&mut [[Rgb; 10]; 10]) -> Result<(), EspError> + Send,
{
    closure: F,
    priority: i32,
    die_flag: SyncBool,
}

impl<F> LedDisplayClosure<F>
where
    F: FnMut(&mut [[Rgb; 10]; 10]) -> Result<(), EspError> + Send,
{
    pub fn new(priority: i32, closure: F) -> Self {
        Self {
            closure,
            priority,
            die_flag: SyncBool::new(false),
        }
    }
}

impl<F> LedDisplay for LedDisplayClosure<F>
where
    F: FnMut(&mut [[Rgb; 10]; 10]) -> Result<(), EspError> + Send,
{
    fn display(&mut self, buf: &mut [[Rgb; 10]; 10]) -> Result<(), EspError> {
        (self.closure)(buf)
    }

    fn priority(&mut self) -> i32 {
        self.priority
    }

    fn should_be_deleted(&mut self) -> bool {
        self.die_flag.load()
    }
}

#[derive(Default)]
pub struct LedScreen {
    displays: Vec<Box<dyn LedDisplay>>,
}

// TODO: Don't redraw static images
impl LedScreen {
    pub fn push(&mut self, display: impl LedDisplay + 'static) {
        self.displays.push(Box::new(display));
    }

    pub fn push_closure<F>(&mut self, priority: i32, closure: F) -> SyncBool
    where
        F: FnMut(&mut [[Rgb; 10]; 10]) -> Result<(), EspError> + Send + 'static,
    {
        let display = LedDisplayClosure::new(priority, closure);
        let die_flag = display.die_flag.clone();
        self.push(display);
        die_flag
    }

    pub fn clear(&mut self) {
        self.displays.clear();
    }

    fn clean_up_displays(&mut self) {
        self.displays.retain_mut(|v| !v.should_be_deleted());
    }

    fn bubble_displays(&mut self) -> Option<&mut Box<dyn LedDisplay>> {
        let mut p1 = i32::MIN;
        for i in 0..self.displays.len() {
            let p2 = self.displays[i].priority();
            if p1 > p2 {
                self.displays.swap(i - 1, i);
            }
            p1 = p2;
        }
        self.displays.last_mut()
    }

    pub fn render_to(&mut self, buf: &mut [[Rgb; 10]; 10]) -> Result<(), EspError> {
        self.clean_up_displays();
        let display = self.bubble_displays();
        if let Some(display) = display {
            display.display(buf)?;
        } else {
            *buf = Default::default();
        }
        Ok(())
    }

    pub fn start_render_thread(pin: impl OutputPin) -> anyhow::Result<Arc<Mutex<Self>>> {
        let screen = Arc::new(Mutex::new(LedScreen::default()));
        let threads_screen = screen.clone();
        thread::Builder::new()
            .stack_size(4 * 1024)
            .name("render".to_string())
            .spawn(move || {
                task::block_on(async {
                    let mut driver = Ws2812RmtDriver::new(pin).unwrap();
                    loop {
                        let mut buf: [[Rgb; 10]; 10] = Default::default();
                        threads_screen.lock().unwrap().render_to(&mut buf).unwrap();
                        driver.transmit(buf.as_flattened()).await.unwrap();
                        sleep(Duration::from_millis(16)); // about 60 draws per second
                    }
                })
            })?;
        Ok(screen)
    }
}
