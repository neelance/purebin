//! Randomness: real, as on Linux (`purebin_machine::random`: a seed the
//! host gives each boot). Output that must be the same every run is the
//! harness's to arrange, or the program's (a seed it takes as an input).

use purebin_machine::args::UserPtr;
use purebin_machine::handler;

handler! {
    /// `getrandom(buf, len, flags)`: fills `buf` with random bytes. The
    /// flags are ignored: it never blocks.
    pub fn getrandom(ctx, buf: UserPtr<u8>, len: usize) -> SysResult {
        Ok(buf.fill_from(ctx, len, |_, out| {
            purebin_machine::random::fill(out);
            Ok(out.len())
        })? as u64)
    }
}
