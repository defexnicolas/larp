//! Which card the host device is made on: the player's pick (F10 `gpu`,
//! `gpu = 2` in `settings.ini`, or `LARP_GPU`), else the first hardware card
//! of DXGI's high-performance order (`host::create_host_device`, #852).
//!
//! The cards are numbered 1, 2, ... in DXGI's high-performance order,
//! software adapters left out. The picked card is tried first; the others
//! follow in their order, so a card the layer cannot use still falls back.
//! The card need not drive the monitor: Windows copies the finished
//! picture to the card the monitor is on.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS,
    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter1, IDXGIFactory6,
};

/// The card asked for: 0 none (the order's first), n the n-th hardware card.
static ASKED: AtomicU32 = AtomicU32::new(0);

/// The card the host device was made on, for the menu.
static IN_USE: Mutex<Option<String>> = Mutex::new(None);

/// The hardware cards' names in the order, read once (for the menu).
static NAMES: OnceLock<Vec<String>> = OnceLock::new();

/// Sets the card asked for (called by `larp-hle::settings::load`, before the
/// host device is made): 0 the order's first, n the n-th hardware card.
pub fn ask(n: u32) {
    ASKED.store(n, Ordering::Relaxed);
}

/// The card asked for: `LARP_GPU` (a number, or `auto`/`0`) wins over the file.
fn asked() -> u32 {
    if let Ok(v) = std::env::var("LARP_GPU") {
        let v = v.trim();
        if v.eq_ignore_ascii_case("auto") || v.eq_ignore_ascii_case("default") {
            return 0;
        }
        if let Ok(n) = v.parse::<u32>() {
            return n;
        }
    }
    ASKED.load(Ordering::Relaxed)
}

/// A card's name from its description.
pub(crate) fn name_of(desc: &DXGI_ADAPTER_DESC1) -> String {
    let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
    String::from_utf16_lossy(&desc.Description[..end]).trim().to_owned()
}

fn is_software(desc: Option<&DXGI_ADAPTER_DESC1>) -> bool {
    desc.is_some_and(|d| d.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0)
}

/// Moves the `asked`-th hardware entry (1-based) to the front; nothing for 0
/// or a number past the hardware entries.
fn put_first<T>(list: &mut Vec<T>, asked: u32, software: impl Fn(&T) -> bool) -> Option<usize> {
    if asked == 0 {
        return None;
    }
    let at = list
        .iter()
        .enumerate()
        .filter(|(_, e)| !software(e))
        .nth(asked as usize - 1)
        .map(|(i, _)| i)?;
    let e = list.remove(at);
    list.insert(0, e);
    Some(at)
}

/// The cards in the order the host device tries them: DXGI's
/// high-performance order (it ends at the first error), the picked card
/// first.
pub(crate) fn order(factory: &IDXGIFactory6) -> Vec<(IDXGIAdapter1, Option<DXGI_ADAPTER_DESC1>)> {
    let mut list = Vec::new();
    // SAFETY: plain enumeration on a live factory.
    while let Ok(adapter) = unsafe {
        factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(list.len() as u32, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
    } {
        // SAFETY: a live adapter.
        let desc = unsafe { adapter.GetDesc1() }.ok();
        list.push((adapter, desc));
    }
    let _ = NAMES.set(
        list.iter()
            .filter(|(_, d)| !is_software(d.as_ref()))
            .map(|(_, d)| d.as_ref().map_or_else(|| "?".to_owned(), name_of))
            .collect(),
    );
    let asked = asked();
    match put_first(&mut list, asked, |(_, d)| is_software(d.as_ref())) {
        Some(_) => {
            let name = list[0].1.as_ref().map_or_else(|| "?".to_owned(), name_of);
            tracing::info!(asked, adapter = %name, "host device: card picked by the gpu setting tried first");
        }
        None if asked != 0 => {
            tracing::warn!(asked, "host device: no card number {asked}; the high-performance order's first is used");
        }
        None => {}
    }
    list
}

/// Records the card the host device was made on.
pub(crate) fn note_in_use(name: &str) {
    *IN_USE.lock().unwrap_or_else(|e| e.into_inner()) = Some(name.to_owned());
}

/// The menu's line: the cards by number and the one in use.
pub fn status() -> String {
    let names = NAMES.get_or_init(|| {
        // SAFETY: plain factory and adapter queries.
        unsafe { CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0)) }
            .map(|f| {
                let mut out = Vec::new();
                let mut i = 0;
                while let Ok(a) = unsafe {
                    f.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
                } {
                    i += 1;
                    let d = unsafe { a.GetDesc1() }.ok();
                    if !is_software(d.as_ref()) {
                        out.push(d.as_ref().map_or_else(|| "?".to_owned(), name_of));
                    }
                }
                out
            })
            .unwrap_or_default()
    });
    let cards = names.iter().enumerate().map(|(i, n)| format!("{} = {n}", i + 1)).collect::<Vec<_>>().join(", ");
    match IN_USE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some(used) => format!("in use: {used} ({cards})"),
        None => cards,
    }
}

#[cfg(test)]
mod tests {
    use super::put_first;

    #[test]
    fn the_picked_hardware_card_goes_first_and_software_ones_are_not_counted() {
        // (name, software)
        let mut l = vec![("sw", true), ("a", false), ("b", false)];
        assert_eq!(put_first(&mut l, 2, |e| e.1), Some(2));
        assert_eq!(l.iter().map(|e| e.0).collect::<Vec<_>>(), ["b", "sw", "a"]);

        let mut l = vec![("a", false), ("b", false)];
        assert_eq!(put_first(&mut l, 0, |e| e.1), None);
        assert_eq!(put_first(&mut l, 3, |e| e.1), None);
        assert_eq!(l.iter().map(|e| e.0).collect::<Vec<_>>(), ["a", "b"]);
    }
}
