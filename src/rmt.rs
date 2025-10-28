use std::{ffi::c_void, ptr, time::Duration};

use anyhow::Context;
use esp_idf_svc::{
    hal::{gpio::OutputPin, task::asynch::Notification},
    sys::{
        esp, rmt_bytes_encoder_config_t, rmt_bytes_encoder_config_t__bindgen_ty_1,
        rmt_channel_handle_t, rmt_del_channel, rmt_del_encoder, rmt_disable, rmt_drv_channel_t,
        rmt_enable, rmt_encoder_handle_t, rmt_new_bytes_encoder, rmt_new_tx_channel,
        rmt_symbol_word_t, rmt_symbol_word_t__bindgen_ty_1, rmt_transmit, rmt_transmit_config_t,
        rmt_tx_channel_config_t, rmt_tx_channel_config_t__bindgen_ty_1, rmt_tx_done_event_data_t,
        rmt_tx_event_callbacks_t, rmt_tx_register_event_callbacks,
        soc_periph_rmt_clk_src_t_RMT_CLK_SRC_DEFAULT, EspError,
    },
};
use zerocopy::{Immutable, IntoBytes};

pub struct RmtTxChannel {
    handle: rmt_channel_handle_t,
    notification: Notification,
    resolution_hz: u32,
}

impl RmtTxChannel {
    fn new_disabled(pin: impl OutputPin, resolution_hz: u32) -> Result<Self, EspError> {
        let notification = Notification::new();

        let mut handle = ptr::null_mut();
        let flags = rmt_tx_channel_config_t__bindgen_ty_1::default();
        let tx_chan_config = rmt_tx_channel_config_t {
            gpio_num: pin.pin(),
            resolution_hz,
            mem_block_symbols: 64,
            trans_queue_depth: 4,
            clk_src: soc_periph_rmt_clk_src_t_RMT_CLK_SRC_DEFAULT,
            intr_priority: 0,
            flags,
        };
        esp!(unsafe { rmt_new_tx_channel(&tx_chan_config, &mut handle) })?;

        Ok(Self {
            handle,
            notification,
            resolution_hz,
        })
    }

    pub fn handle(&self) -> rmt_channel_handle_t {
        self.handle
    }

    pub fn new(pin: impl OutputPin, resolution_hz: u32) -> Result<Self, EspError> {
        let channel = RmtTxChannel::new_disabled(pin, resolution_hz)?;
        esp!(unsafe { rmt_enable(channel.handle()) })?;
        Ok(channel)
    }

    pub async fn transmit<T: ?Sized>(
        &self,
        encoder: &impl RmtEncoder<T>,
        value: &T,
    ) -> Result<(), EspError> {
        let bytes = encoder.get_bytes(value);

        #[link_section = ".iram1"]
        extern "C" fn callback(
            _: *mut rmt_drv_channel_t,
            _: *const rmt_tx_done_event_data_t,
            data: *mut c_void,
        ) -> bool {
            // SAFETY: the notification is not mutated and is valid, since we have a &mut self
            let notification = unsafe { &*(data as *mut Notification) };

            // TODO: make this faster by moving into IRAM
            notification.notify_lsb();

            true
        }

        let cbs = rmt_tx_event_callbacks_t {
            on_trans_done: Some(callback),
        };

        esp!(unsafe {
            rmt_tx_register_event_callbacks(
                self.handle(),
                &cbs,
                &self.notification as *const _ as _,
            )
        })?;

        esp!(unsafe {
            rmt_transmit(
                self.handle(),
                encoder.handle(),
                bytes.as_ptr() as _,
                bytes.len(),
                &rmt_transmit_config_t::default(),
            )
        })?;

        self.notification.wait().await;

        Ok(())
    }

    pub fn new_high_low_symb(&self, high: Duration, low: Duration) -> anyhow::Result<RmtSymbol> {
        let high_ticks = ((high.as_secs_f32() * self.resolution_hz as f32) as i32)
            .try_into()
            .context("Too high resolution for given duration")?;
        let low_ticks = ((low.as_secs_f32() * self.resolution_hz as f32) as i32)
            .try_into()
            .context("Too high resolution for given duration")?;

        Ok(RmtSymbol::new(high_ticks, true, low_ticks, false))
    }
}

impl Drop for RmtTxChannel {
    fn drop(&mut self) {
        let r = esp!(unsafe { rmt_disable(self.handle()) });
        if let Err(e) = r {
            log::error!("Error while dropping RmtTxChannel: {e}");
        }

        let r = esp!(unsafe { rmt_del_channel(self.handle()) });
        if let Err(e) = r {
            log::error!("Error while dropping RmtTxChannel: {e}");
        }
    }
}

#[derive(Clone, Copy)]
pub struct RmtSymbol(rmt_symbol_word_t);

impl From<RmtSymbol> for rmt_symbol_word_t {
    fn from(val: RmtSymbol) -> Self {
        val.0
    }
}

impl RmtSymbol {
    pub fn new(duration0: u16, level0: bool, duration1: u16, level1: bool) -> Self {
        let mut symb: rmt_symbol_word_t__bindgen_ty_1 = Default::default();
        symb.set_duration0(duration0);
        symb.set_level0(level0 as _);
        symb.set_duration1(duration1);
        symb.set_level1(level1 as _);
        Self(rmt_symbol_word_t {
            __bindgen_anon_1: symb,
        })
    }
}

pub struct RmtBytesEncoder(rmt_encoder_handle_t);

impl RmtBytesEncoder {
    pub fn new(bit0: RmtSymbol, bit1: RmtSymbol, msb_first: bool) -> Result<Self, EspError> {
        let mut flags: rmt_bytes_encoder_config_t__bindgen_ty_1 = Default::default();
        flags.set_msb_first(msb_first as _);

        let mut encoder: rmt_encoder_handle_t = ptr::null_mut();
        let encoder_config = rmt_bytes_encoder_config_t {
            bit0: bit0.into(),
            bit1: bit1.into(),
            flags,
        };
        esp!(unsafe { rmt_new_bytes_encoder(&encoder_config, &mut encoder) })?;

        Ok(Self(encoder))
    }

    pub fn handle(&self) -> rmt_encoder_handle_t {
        self.0
    }
}

impl Drop for RmtBytesEncoder {
    fn drop(&mut self) {
        let r = esp!(unsafe { rmt_del_encoder(self.handle()) });
        if let Err(e) = r {
            log::error!("Error while dropping RmtBytesEncoder: {e}");
        }
    }
}

/// # Safety
/// Implementer must ensure the encoder handles the bytes without UB
pub unsafe trait RmtEncoder<T: ?Sized> {
    /// Must return a valid handle to the encoder
    /// This will be passed straight to transmit
    fn handle(&self) -> rmt_encoder_handle_t;

    /// Must return bytes that the encoder can interpret
    /// This will be passed straight to transmit
    fn get_bytes<'a>(&self, value: &'a T) -> &'a [u8];
}

/// # Safety
/// `rmt_bytes_encoder` can encode any bytes
/// Note that this does not mean the device can interpret it
unsafe impl<T: IntoBytes + Immutable + ?Sized> RmtEncoder<T> for RmtBytesEncoder {
    fn handle(&self) -> rmt_encoder_handle_t {
        self.0
    }

    fn get_bytes<'a>(&self, value: &'a T) -> &'a [u8] {
        value.as_bytes()
    }
}
