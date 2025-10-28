use std::ffi::CStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;
use std::{thread::sleep, time::Duration};

use esp_idf_svc::hal::gpio::{InputPin, PinDriver};
use esp_idf_svc::hal::prelude::*;
use esp_idf_svc::hal::task;
use esp_idf_svc::sys::vTaskGetRunTimeStats;
use phbadge_rs::button::{Button, ButtonConfig, ButtonEvent, UserWaitType};
use phbadge_rs::led::{LedScreen, Rgb};

fn counter_go(counter: &mut u8, direction: i8, amount: u32) {
    match amount {
        0..128 => {
            *counter =
                counter.saturating_add_signed(direction * TryInto::<i8>::try_into(amount).unwrap())
        }
        128..255 => {
            *counter = counter.saturating_add_signed(direction * 127);
            *counter = counter
                .saturating_add_signed(direction * TryInto::<i8>::try_into(amount - 127).unwrap())
        }
        255.. => {
            *counter = if direction == 1 { 255 } else { 0 };
        }
    }
}

fn spawn_leds_button_handler(
    pin: impl InputPin,
    brightness: Arc<Mutex<u8>>,
    screen: Arc<Mutex<LedScreen>>,
) -> Arc<AtomicBool> {
    let die_flag = Arc::new(AtomicBool::new(false));
    let threads_die_flag = die_flag.clone();

    thread::Builder::new()
        .stack_size(4 * 1024)
        .name("button_handler".to_string())
        .spawn(move || {
            task::block_on(async {
                let mut button =
                    Button::new(PinDriver::input(pin).unwrap(), ButtonConfig::default());
                let mut direction = 1;

                const SPEED: f32 = 50.0; // brightness per second

                while !threads_die_flag.load(Ordering::Relaxed) {
                    match button.wait().await {
                        Some(ButtonEvent::JustDown) => {
                            direction *= -1;
                        }
                        Some(ButtonEvent::HeldDown) => {
                            let die_flag = {
                                let brightness = brightness.clone();
                                screen.lock().unwrap().push_closure(
                                    1,
                                    move |buf: &mut [[Rgb; 10]; 10]| {
                                        let br = *brightness.lock().unwrap();
                                        let count = (br as u32 * 100 / 255) as u8;
                                        buf.as_flattened_mut()[..count as usize].fill(Rgb::red());
                                        Ok(())
                                    },
                                )
                            };
                            let mut rem = 0.0;
                            loop {
                                let before = Instant::now();
                                let res = button
                                    .wait_for(UserWaitType::EventOrTimeout(
                                        ButtonEvent::JustUp,
                                        before + Duration::from_millis(16),
                                    ))
                                    .await;
                                let count = before.elapsed().as_secs_f32() * SPEED + rem;
                                rem = count.fract();
                                counter_go(
                                    &mut brightness.lock().unwrap(),
                                    direction,
                                    count.trunc() as u32,
                                );
                                if res.is_some() {
                                    break;
                                }
                            }
                            die_flag.set();
                        }
                        _ => {}
                    }
                }
            })
        })
        .unwrap();
    die_flag
}

fn main() {
    esp_idf_svc::sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();

    log::info!("Hello, world!");

    let peripherals = Peripherals::take().unwrap();

    let screen = LedScreen::start_render_thread(peripherals.pins.gpio33).unwrap();

    let brightness = Arc::new(Mutex::new(5));

    let _leds_button_die_flag =
        spawn_leds_button_handler(peripherals.pins.gpio16, brightness.clone(), screen.clone());

    let _handle = thread::Builder::new()
        .stack_size(4 * 1024)
        .name("draw".to_string())
        .spawn(move || {
            task::block_on(async {
                let hue = Arc::new(Mutex::new(0));

                {
                    let hue = hue.clone();
                    screen
                        .lock()
                        .unwrap()
                        .push_closure(-1, move |buf: &mut [[Rgb; 10]; 10]| {
                            let color = Rgb::from_hsv(
                                *hue.lock().unwrap(),
                                255,
                                *brightness.lock().unwrap(),
                            );
                            *buf = [[color; 10]; 10];
                            Ok(())
                        });
                }

                loop {
                    sleep(Duration::from_millis(100));
                    {
                        let mut hue = hue.lock().unwrap();
                        *hue = hue.wrapping_add(10);
                    }
                }
            })
        })
        .unwrap();
    let mut tasklist = vec![0u8; 1000];
    loop {
        sleep(Duration::from_secs(5));
        let p = tasklist.as_mut_ptr();
        unsafe { vTaskGetRunTimeStats(p) };
        let s = unsafe { CStr::from_ptr(p) }.to_string_lossy();
        log::info!("\n{}", s);
    }
}
