//! Client order ids. The core derives them for every exchange, so a resend after a lost answer is
//! recognised by lookup.

use sha2::{Digest, Sha256};

/// clOrdId allows only 32 alphanumerics. Hashing keeps it deterministic for any local key.
pub fn to_cl_ord_id(client_order_id: &str) -> String {
    hex32(client_order_id)
}

/// Distinct hash input from `to_cl_ord_id` so an order and its algo can never share an id.
pub fn to_algo_cl_ord_id(local_order_id: &str) -> String {
    hex32(&format!("algo:{local_order_id}"))
}

fn hex32(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex.truncate(32);
    hex
}
