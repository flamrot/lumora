//! ASRock Polychrome (USB) motherboard lighting. Not implemented yet.

use super::RgbDevice;
use anyhow::Result;
use hidapi::HidApi;

pub fn discover(_api: &HidApi) -> Result<Vec<Box<dyn RgbDevice>>> {
    Ok(vec![])
}
