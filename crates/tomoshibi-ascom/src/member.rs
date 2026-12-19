// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! ASCOM members by name, whatever carries them.

use tomoshibi_runtime::device::DeviceError;

/// An argument to a property write or a method.
#[derive(Clone, Debug, PartialEq)]
pub enum Arg {
    Bool(bool),
    /// A 16-bit integer, as ASCOM's enumerations go over COM.
    Short(i16),
    Int(i32),
    Float(f64),
    Str(String),
}

impl Arg {
    /// The value as Alpaca writes it in a form.
    pub fn form(&self) -> String {
        match self {
            Arg::Bool(b) => if *b { "True" } else { "False" }.into(),
            Arg::Short(v) => v.to_string(),
            Arg::Int(v) => v.to_string(),
            Arg::Float(v) => v.to_string(),
            Arg::Str(s) => s.clone(),
        }
    }
}

/// What a property read or a method returned.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Empty,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
}

fn wrong(what: &str, v: &Value) -> DeviceError {
    DeviceError::Failed(format!("expected {what}, the driver returned {v:?}"))
}

impl Value {
    pub fn as_bool(&self) -> Result<bool, DeviceError> {
        match self {
            Value::Bool(b) => Ok(*b),
            Value::Int(i) => Ok(*i != 0),
            v => Err(wrong("a boolean", v)),
        }
    }

    pub fn as_f64(&self) -> Result<f64, DeviceError> {
        match self {
            Value::Float(f) if f.is_finite() => Ok(*f),
            Value::Int(i) => Ok(*i as f64),
            v => Err(wrong("a number", v)),
        }
    }

    pub fn as_i64(&self) -> Result<i64, DeviceError> {
        match self {
            Value::Int(i) => Ok(*i),
            Value::Float(f) if f.fract() == 0.0 && f.abs() < 9e15 => Ok(*f as i64),
            v => Err(wrong("an integer", v)),
        }
    }

    pub fn as_str(&self) -> Result<String, DeviceError> {
        match self {
            Value::Str(s) => Ok(s.clone()),
            v => Err(wrong("text", v)),
        }
    }
}

/// A camera image, row by row, top left first.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u16>,
}

impl Image {
    /// ASCOM image arrays are indexed `[x, y]` with `y` varying fastest
    /// in Alpaca's order. This turns them into rows.
    pub fn from_columns(width: usize, height: usize, columns: &[i64]) -> Result<Self, DeviceError> {
        if width.checked_mul(height) != Some(columns.len()) || width == 0 || height == 0 {
            return Err(DeviceError::Failed(format!(
                "an image of {width}x{height} came with {} pixels",
                columns.len()
            )));
        }
        let mut pixels = vec![0u16; columns.len()];
        for x in 0..width {
            for y in 0..height {
                pixels[y * width + x] = clamp(columns[x * height + y]);
            }
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }
}

/// An ASCOM pixel value as a 16-bit pixel.
pub fn clamp(v: i64) -> u16 {
    v.clamp(0, u16::MAX as i64) as u16
}

/// ASCOM members by name: an Alpaca device or a COM driver.
///
/// Names are spelled as ASCOM spells them (`StartExposure`,
/// `IsPulseGuiding`); Alpaca lower-cases them for its URLs and uses
/// argument names as form fields, while COM passes arguments in order.
pub trait Backend: Send {
    /// The device, for logs and messages.
    fn describe(&self) -> String;
    fn get(&mut self, name: &str) -> Result<Value, DeviceError>;
    fn put(&mut self, name: &str, value: Arg) -> Result<(), DeviceError>;
    fn call(&mut self, name: &str, args: &[(&str, Arg)]) -> Result<Value, DeviceError>;
    /// The camera's `ImageArray`.
    fn image(&mut self) -> Result<Image, DeviceError>;
    /// Whether writing `Connected = false` ends only this client's
    /// connection. COM local servers count their clients; many Alpaca
    /// servers do not, and would disconnect NINA's mount with ours.
    fn disconnect_is_private(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_become_rows_and_values_are_clamped() {
        // 3 wide, 2 high: [x][y]
        let columns = [0, 3, 1, 4, 2, 70000];
        let img = Image::from_columns(3, 2, &columns).unwrap();
        assert_eq!(img.pixels, vec![0, 1, 2, 3, 4, 65535]);
        assert!(Image::from_columns(3, 3, &columns).is_err());
        assert_eq!(clamp(-5), 0);
    }

    #[test]
    fn values_convert_as_ascom_drivers_send_them() {
        assert!(Value::Int(1).as_bool().unwrap());
        assert_eq!(Value::Int(3).as_f64().unwrap(), 3.0);
        assert_eq!(Value::Float(4.0).as_i64().unwrap(), 4);
        assert!(Value::Float(f64::NAN).as_f64().is_err());
        assert!(Value::Str("x".into()).as_bool().is_err());
        assert_eq!(Arg::Bool(true).form(), "True");
    }
}
