//! Raw bytes of an LMDB state store file checked by `store_pages`.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    emfor_fuzz::on_worker_stack(|| {
        let _ = emfor_daemon::store_pages::check_bytes(data);
    });
});
