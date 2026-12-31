//! The text behind the QR code (IF-2): `orgzr1:` then base64url of `{"addr":..,"secret":..}`.

use std::fmt;
use std::str::FromStr;

use data_encoding::{BASE64URL_NOPAD, HEXLOWER, HEXLOWER_PERMISSIVE};
use iroh::EndpointAddr;
use serde::{Deserialize, Serialize};

use crate::NetError;

const PREFIX: &str = "orgzr1:";

/// Lets one device pair with the one that made it.
pub struct Invite {
    pub(crate) addr: EndpointAddr,
    pub(crate) secret: [u8; 16],
    pub(crate) expires_at: i64,
}

#[derive(Serialize, Deserialize)]
struct Text {
    addr: EndpointAddr,
    secret: String,
}

impl Invite {
    /// Milliseconds since 1970. 0 for an invite read from its text: only the inviting device
    /// knows when it expires.
    pub fn expires_at(&self) -> i64 {
        self.expires_at
    }

    pub(crate) fn secret_hex(&self) -> String {
        HEXLOWER.encode(&self.secret)
    }
}

impl fmt::Display for Invite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = Text {
            addr: self.addr.clone(),
            secret: self.secret_hex(),
        };
        let json = serde_json::to_vec(&text).map_err(|_| fmt::Error)?;
        write!(f, "{PREFIX}{}", BASE64URL_NOPAD.encode(&json))
    }
}

impl FromStr for Invite {
    type Err = NetError;

    fn from_str(text: &str) -> Result<Invite, NetError> {
        parse(text).ok_or(NetError::InvalidInvite)
    }
}

fn parse(text: &str) -> Option<Invite> {
    let body = text.strip_prefix(PREFIX)?;
    let json = BASE64URL_NOPAD.decode(body.as_bytes()).ok()?;
    let text: Text = serde_json::from_slice(&json).ok()?;
    let secret = HEXLOWER_PERMISSIVE.decode(text.secret.as_bytes()).ok()?;
    Some(Invite {
        addr: text.addr,
        secret: secret.try_into().ok()?,
        expires_at: 0,
    })
}
