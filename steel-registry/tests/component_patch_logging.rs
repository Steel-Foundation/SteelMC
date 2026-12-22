//! Decoding an untrusted item stack must not log per nested item.

use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};

use log::{LevelFilter, Log, Metadata, Record};

use steel_registry::data_components::vanilla_components::BUNDLE_CONTENTS;
use steel_registry::item_stack::ItemStack;
use steel_registry::{REGISTRY, RegistryEntry as _, RegistryExt as _};
use steel_registry::{init_vanilla_registry, vanilla_items};
use steel_utils::codec::VarInt;
use steel_utils::serial::WriteTo as _;

const NESTED_ITEMS: i32 = 1_000;

static INFO_RECORDS: AtomicUsize = AtomicUsize::new(0);

struct CountingLogger;

impl Log for CountingLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Info
    }

    fn log(&self, record: &Record<'_>) {
        if self.enabled(record.metadata()) {
            INFO_RECORDS.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn flush(&self) {}
}

fn put(bytes: &mut Vec<u8>, value: i32) {
    VarInt(value).write(bytes).expect("VarInt should encode");
}

#[test]
fn untrusted_nested_items_do_not_log_per_item() {
    init_vanilla_registry();
    let stone = i32::try_from(vanilla_items::STONE.id()).expect("item id fits");
    let bundle_contents = REGISTRY
        .data_components
        .id_from_key(BUNDLE_CONTENTS.key())
        .and_then(|id| i32::try_from(id).ok())
        .expect("bundle_contents is registered");

    let mut contents = Vec::new();
    put(&mut contents, NESTED_ITEMS);
    for _ in 0..NESTED_ITEMS {
        // item id, count, added components, removed components
        for value in [stone, 1, 0, 0] {
            put(&mut contents, value);
        }
    }

    let mut stack = Vec::new();
    for value in [1, stone, 1, 0, bundle_contents] {
        put(&mut stack, value);
    }
    put(
        &mut stack,
        i32::try_from(contents.len()).expect("length fits"),
    );
    stack.extend(contents);

    log::set_logger(&CountingLogger).expect("logger is installed once");
    log::set_max_level(LevelFilter::Info);
    let decoded = ItemStack::read_untrusted(&mut Cursor::new(stack.as_slice()));
    let records = INFO_RECORDS.load(Ordering::Relaxed);

    assert!(decoded.is_ok());
    assert!(
        records < usize::try_from(NESTED_ITEMS).expect("count fits"),
        "one untrusted stack emitted {records} info records"
    );
}
