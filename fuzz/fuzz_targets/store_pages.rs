//! Raw bytes of an LMDB state store file checked under both `store-check`
//! and daemon start-time rules (`store_pages::fuzz_check`).
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    emfor_fuzz::on_worker_stack(|| emfor_daemon::store_pages::fuzz_check(data));
});
