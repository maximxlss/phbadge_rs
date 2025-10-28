use std::{
    future::Future,
    pin::pin,
    time::{Duration, Instant},
};

use esp_idf_svc::{
    hal::gpio::PinDriver,
    timer::{EspAsyncTimer, EspTaskTimerService},
};
use futures::FutureExt;

/// Various [Button](crate::Button) parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ButtonConfig {
    /// How much time the button should be pressed to in order to count it as a press.
    pub debounce: Duration,
    /// How much time the button should not be held to be released.
    pub release: Duration,
    /// How much time the button should be pressed to be held.
    pub hold: Duration,
    /// Button direction.
    pub mode: Mode,
}

/// Button direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Active 0.
    #[default]
    PullUp,
    /// Active 1.
    PullDown,
}

impl Mode {
    /// Is button activated by logic zero?
    pub const fn is_pullup(&self) -> bool {
        matches!(self, Mode::PullUp)
    }

    /// Is button activated by logic one?
    pub const fn is_pulldown(&self) -> bool {
        !self.is_pullup()
    }
}

impl ButtonConfig {
    /// Returns new [ButtonConfig].
    ///
    /// As a general rule, `debounce` time is less then `release` time and `hold` time is larger them both.
    pub const fn new(debounce: Duration, release: Duration, hold: Duration, mode: Mode) -> Self {
        Self {
            debounce,
            release,
            hold,
            mode,
        }
    }
}

/// Default debounce time for a button.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_micros(900);
/// Default release time for a button.
pub const DEFAULT_RELEASE: Duration = Duration::from_millis(200);
/// Default hold time for a button.
pub const DEFAULT_HOLD: Duration = Duration::from_millis(500);

impl Default for ButtonConfig {
    fn default() -> Self {
        Self {
            debounce: DEFAULT_DEBOUNCE,
            release: DEFAULT_RELEASE,
            hold: DEFAULT_HOLD,
            mode: Mode::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// The button has been just pressed, so it is in *down* position.
    Down(Instant),
    /// Debounced press.
    Pressed(Instant),
    /// The button has been just released, so it is in *up* position.
    Up(Instant),
    /// The button is being held.
    Held(Instant),
    /// Fully released state, idle.
    Released,
    /// Initial state.
    Unknown,
}

/// An abstraction over different switching APIs.
pub trait PinWrapper {
    /// Is source on?
    fn is_high(&mut self) -> bool;

    /// Is source off?
    fn is_low(&mut self) -> bool {
        !self.is_high()
    }

    fn wait_for_high(&mut self) -> impl Future<Output = ()> + Send;
    fn wait_for_low(&mut self) -> impl Future<Output = ()> + Send;

    fn wait_for_pressed(&mut self, config: &ButtonConfig) -> impl std::future::Future<Output = ()> {
        async {
            match config.mode {
                Mode::PullUp => self.wait_for_low().await,
                Mode::PullDown => self.wait_for_high().await,
            }
        }
    }

    fn wait_for_released(
        &mut self,
        config: &ButtonConfig,
    ) -> impl std::future::Future<Output = ()> {
        async {
            match config.mode {
                Mode::PullUp => self.wait_for_high().await,
                Mode::PullDown => self.wait_for_low().await,
            }
        }
    }
}

impl<T, MODE> PinWrapper for PinDriver<'_, T, MODE>
where
    T: esp_idf_svc::hal::gpio::Pin,
    MODE: esp_idf_svc::hal::gpio::InputMode,
{
    fn is_high(&mut self) -> bool {
        PinDriver::is_high(self)
    }

    fn is_low(&mut self) -> bool {
        PinDriver::is_low(self)
    }

    async fn wait_for_high(&mut self) {
        PinDriver::wait_for_high(self).await.unwrap()
    }

    async fn wait_for_low(&mut self) {
        PinDriver::wait_for_low(self).await.unwrap()
    }
}

/// A type of delay a button may await
///
/// Keep in mind that in this context a button is in pressed position
/// as long as the pin is in pressed position. At this point it is
/// unknown if it will be debounced or will be a hold, etc.
/// If you intend to wait for a finished press, you should use your
/// own machinery that doesn't block the button ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitType {
    /// Do not wait, continue immediately
    None,
    /// Wait until the button is in pressed position
    UntilPinPressed,
    /// Wait until the button is in released position
    UntilPinReleased,
    /// Wait until the button is in pressed position or [Instant] is reached
    UntilPinPressedOr(Instant),
    /// Wait until the button is in released position or [Instant] is reached
    UntilPinReleasedOr(Instant),
}

impl WaitType {
    async fn await_pin<P: PinWrapper>(&self, pin: &mut P, config: &ButtonConfig) {
        match self {
            WaitType::None => (),
            WaitType::UntilPinPressed | WaitType::UntilPinPressedOr(_) => {
                pin.wait_for_pressed(config).await
            }
            WaitType::UntilPinReleased | WaitType::UntilPinReleasedOr(_) => {
                pin.wait_for_released(config).await
            }
        }
    }

    async fn await_pin_or_instant<P: PinWrapper>(
        &self,
        pin: &mut P,
        config: &ButtonConfig,
        timer: &mut EspAsyncTimer,
        instant: Instant,
    ) {
        futures::select! {
            _ = pin!(self.await_pin(pin, config).fuse()) => {},
            _ = pin!(timer.wait_until(instant).fuse()) => {},
        }
    }

    fn instant(&self) -> Option<Instant> {
        match self {
            WaitType::None | WaitType::UntilPinReleased | WaitType::UntilPinPressed => None,
            WaitType::UntilPinPressedOr(instant) | WaitType::UntilPinReleasedOr(instant) => {
                Some(*instant)
            }
        }
    }

    pub async fn await_with_timeout<P: PinWrapper>(
        &self,
        pin: &mut P,
        config: &ButtonConfig,
        timer: &mut EspAsyncTimer,
        timeout: Option<Instant>,
    ) {
        let next_instant = match (self.instant(), timeout) {
            (None, None) => None,
            (None, s) => s,
            (s, None) => s,
            (Some(i1), Some(i2)) => Some(i1.min(i2)),
        };
        if let Some(instant) = next_instant {
            self.await_pin_or_instant(pin, config, timer, instant).await;
        } else {
            self.await_pin(pin, config).await;
        }
    }
}

pub enum UserWaitType {
    /// Wait for any event
    Anything,
    /// Wait for any event or an instant to arrive
    Timeout(Instant),
    /// Wait for a certain event
    Event(ButtonEvent),
    /// Wait for a certain event or instant to arrive
    EventOrTimeout(ButtonEvent, Instant),
}

impl UserWaitType {
    pub fn instant(&self) -> Option<Instant> {
        match self {
            UserWaitType::Anything | UserWaitType::Event(_) => None,
            UserWaitType::Timeout(instant) | UserWaitType::EventOrTimeout(_, instant) => {
                Some(*instant)
            }
        }
    }

    pub fn event(&self) -> Option<ButtonEvent> {
        match self {
            UserWaitType::Anything | UserWaitType::Timeout(_) => None,
            UserWaitType::Event(event) | UserWaitType::EventOrTimeout(event, _) => Some(*event),
        }
    }
}

/// Something that can wait until an [Instant]
pub trait Timer {
    /// Wait until an [Instant]
    fn wait_until(&mut self, instant: Instant) -> impl Future<Output = ()> + Send;
}

impl Timer for EspAsyncTimer {
    async fn wait_until(&mut self, instant: Instant) {
        self.after(instant.duration_since(Instant::now()))
            .await
            .unwrap()
    }
}

pub struct Button<P: PinWrapper> {
    pub pin: P,
    timer: EspAsyncTimer,
    config: ButtonConfig,
    state: State,
    clicks: usize,
    holds: usize,
    held: Option<Duration>,
    next_wait: WaitType,
    user_wait: UserWaitType,
}

impl<P: PinWrapper + Send> Button<P> {
    /// Creates a new [Button].
    pub fn new(pin: P, config: ButtonConfig) -> Self {
        Self {
            pin,
            timer: EspTaskTimerService::new().unwrap().timer_async().unwrap(),
            config,
            state: State::Unknown,
            clicks: 0,
            holds: 0,
            held: None,
            next_wait: WaitType::None,
            user_wait: UserWaitType::Anything,
        }
    }

    pub fn clicks(&self) -> usize {
        self.clicks
    }

    pub fn holds(&self) -> usize {
        self.holds
    }

    /// Resets clicks amount and held time after release.
    ///
    /// Example:
    ///
    /// In this example, reset method makes "Clicked!" print once per click.
    /// ```ignore
    /// let mut button = Button::new(pin, ButtonConfig::default());
    ///
    /// loop {
    ///     button.tick();
    ///     
    ///     if button.is_clicked() {
    ///         println!("Clicked!");
    ///     }
    ///
    ///     button.reset();
    /// }
    /// ```
    pub fn reset(&mut self) {
        if self.state == State::Released {
            self.clicks = 0;
            self.holds = 0;
            self.held = None;
        }
    }

    /// Returns [true] if the button was pressed once before release.
    pub fn is_clicked(&self) -> bool {
        self.clicks() == 1
    }

    /// Returns [true] if the button was pressed twice before release.
    pub fn is_double_clicked(&self) -> bool {
        self.clicks() == 2
    }

    /// Returns [true] if the button was pressed three times before release.
    pub fn is_triple_clicked(&self) -> bool {
        self.clicks() == 3
    }

    /// Returns holding duration before the last release.
    /// Returns [None] if the button is still being held, not released or was not held at all.
    pub fn held_time(&self) -> Option<Duration> {
        if self.state == State::Released {
            self.held
        } else {
            None
        }
    }

    /// Returns current holding duration.
    /// Returns [None] if the button is not being held.
    pub fn current_holding_time(&self) -> Option<Duration> {
        if let State::Held(dur) = &self.state {
            Some(dur.elapsed())
        } else {
            None
        }
    }

    /// Returns current button state.
    pub const fn raw_state(&self) -> &State {
        &self.state
    }

    /// Returns current amount of clicks, ignoring release timeout.
    pub const fn raw_clicks(&self) -> usize {
        self.clicks
    }

    /// Returns current amount of holds (how many times the button was held), ignoring release timeout.
    pub const fn raw_holds(&self) -> usize {
        self.holds
    }

    /// Updates button state.
    /// Should be called after [wait]
    fn tick(&mut self) -> Option<ButtonEvent> {
        let state = self.state;
        match state {
            State::Released | State::Unknown => {
                if self.is_pin_pressed() {
                    self.clicks = 1;
                    self.holds = 0;
                    self.held = None;
                    let new_instant = Instant::now();
                    self.state = State::Down(new_instant);
                    self.next_wait =
                        WaitType::UntilPinReleasedOr(new_instant + self.config.debounce);
                    Some(ButtonEvent::JustDown)
                } else {
                    self.state = State::Released;
                    self.next_wait = WaitType::UntilPinPressed;
                    None
                }
            }
            State::Down(elapsed) => {
                if self.is_pin_pressed() {
                    if elapsed.elapsed() >= self.config.debounce {
                        self.state = State::Pressed(elapsed);
                        self.next_wait = WaitType::UntilPinReleasedOr(elapsed + self.config.hold);
                        Some(ButtonEvent::Pressed)
                    } else {
                        // debounce
                        self.next_wait =
                            WaitType::UntilPinReleasedOr(elapsed + self.config.debounce);
                        None
                    }
                } else {
                    // FIXME: in case this ghost click was in the middle of waiting after Up
                    //        this is incorrect and will not allow to continue the streak
                    self.state = State::Released;
                    self.next_wait = WaitType::UntilPinPressed;
                    self.clicks -= 1;
                    Some(ButtonEvent::Debounced)
                }
            }
            State::Pressed(elapsed) => {
                if self.is_pin_pressed() {
                    if elapsed.elapsed() >= self.config.hold {
                        // Do not count a click that leads to a hold
                        self.clicks -= 1;
                        self.holds += 1;
                        self.state = State::Held(elapsed);
                        self.next_wait = WaitType::UntilPinReleased;
                        Some(ButtonEvent::HeldDown)
                    } else {
                        // holding
                        self.next_wait = WaitType::UntilPinReleasedOr(elapsed + self.config.hold);
                        None
                    }
                } else {
                    let new_instant = Instant::now();
                    self.state = State::Up(new_instant);
                    self.next_wait = WaitType::UntilPinPressedOr(new_instant + self.config.release);
                    Some(ButtonEvent::JustUp)
                }
            }
            State::Up(elapsed) => {
                if elapsed.elapsed() < self.config.release {
                    if self.is_pin_pressed() {
                        self.clicks += 1;
                        let new_instant = Instant::now();
                        self.state = State::Down(new_instant);
                        self.next_wait =
                            WaitType::UntilPinReleasedOr(new_instant + self.config.debounce);
                        Some(ButtonEvent::JustDown)
                    } else {
                        // waiting for the release timeout
                        self.next_wait = WaitType::UntilPinPressedOr(elapsed + self.config.release);
                        None
                    }
                } else {
                    self.state = State::Released;
                    self.next_wait = WaitType::UntilPinPressed;
                    Some(ButtonEvent::Released)
                }
            }
            State::Held(elapsed) => {
                if self.is_pin_released() {
                    // TODO: save prior held time?
                    self.held = Some(elapsed.elapsed());
                    let new_instant = Instant::now();
                    self.state = State::Up(new_instant);
                    self.next_wait = WaitType::UntilPinPressedOr(new_instant + self.config.release);
                    Some(ButtonEvent::JustUp)
                } else {
                    // holding
                    self.next_wait = WaitType::UntilPinReleased;
                    None
                }
            }
        }
    }

    /// Reads current pin status, returns [true] if the button pin is released without debouncing.
    fn is_pin_released(&mut self) -> bool {
        self.pin.is_high() == self.config.mode.is_pullup()
    }

    /// Reads current pin status, returns [true] if the button pin is pressed without debouncing.
    fn is_pin_pressed(&mut self) -> bool {
        !self.is_pin_released()
    }

    pub async fn wait_for(&mut self, wait_type: UserWaitType) -> Option<ButtonEvent> {
        self.user_wait = wait_type;
        self._wait().await
    }

    pub async fn wait(&mut self) -> Option<ButtonEvent> {
        self.wait_for(UserWaitType::Anything).await
    }

    /// Tick until the next requested event
    async fn _wait(&mut self) -> Option<ButtonEvent> {
        while self.user_wait.instant().is_none_or(|i| i > Instant::now()) {
            self.next_wait
                .await_with_timeout(
                    &mut self.pin,
                    &self.config,
                    &mut self.timer,
                    self.user_wait.instant(),
                )
                .await;
            let event = self.tick();
            match event {
                Some(event) if self.user_wait.event().is_none_or(|e| e == event) => {
                    return Some(event);
                }
                _ => {}
            }
        }
        None
    }
}

// TODO: the two use cases probably should be two different controllers

/// Events the button may emit.
/// If you want to process gestures, you probably want [Released]
/// If you want to process continuous input, you probably want [Pressed] and [JustUp]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonEvent {
    /// Button was just pressed.
    /// Will be followed by [Debounced] or [SurePressed].
    JustDown,

    /// Button was released before config.debounce duration.
    /// After this nothing follows till the next press.
    /// Known bug: this cancels the streak without StreakConfirmed.
    Debounced,

    /// Button had been pressed for config.debounce duration.
    /// This probably should be your starting point.
    /// Will be followed by [SureHold] or [JustReleased].
    Pressed,

    /// Button had been pressed for config.hold duration.
    /// Will be followed by [JustUp].
    HeldDown,

    /// Button was just released.
    /// Will be followed by [JustDown] or [StreakConfirmed].
    JustUp,

    /// Button had been released for config.release duration.
    /// You probably want to check the type of press after this.
    /// After this nothing follows till the next press.
    Released,
}
