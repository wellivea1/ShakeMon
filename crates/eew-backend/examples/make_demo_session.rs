//! Writes a synthetic historical session, so the alpha can be tried without
//! private data.
//!
//! The work is in `eew_backend::demo_session`, where the suite opens what this
//! writes. A generator that reports success while producing an unopenable
//! descriptor is worse than no generator, so the claim is tested rather than
//! made here.
//!
//! ```text
//! cargo run -p eew-backend --example make_demo_session -- <directory>
//! cargo xtask alpha <directory>/session.json
//! ```

// A generator reports where it put things; that is the whole of its job.
#![allow(
    clippy::print_stdout,
    reason = "a generator tells the caller what it wrote"
)]

use std::{error::Error, path::PathBuf};

fn main() -> Result<(), Box<dyn Error>> {
    let directory = PathBuf::from(
        std::env::args()
            .nth(1)
            .ok_or("usage: make_demo_session <directory>")?,
    );
    let written = eew_backend::demo_session::write(&directory)?;
    for path in &written.files {
        println!("wrote {}", path.display());
    }
    println!("try it: cargo xtask alpha {}", written.descriptor.display());
    Ok(())
}
