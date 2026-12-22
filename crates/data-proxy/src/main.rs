//! `dataproxy` entry point (`src/index.ts`).

fn main() {
	// Before any thread exists: dotenvx sets process environment variables.
	data_proxy::dotenvx::config_from_process_env();

	let matches = data_proxy::cli::parse_args();

	let runtime = tokio::runtime::Builder::new_multi_thread()
		.enable_all()
		.thread_stack_size(8 * 1024 * 1024)
		.build()
		.expect("failed to build the tokio runtime");
	runtime.block_on(data_proxy::cli::dispatch(matches));
	data_proxy::logger::flush();
	// Background tasks (log flusher, telemetry exporter) must not keep the
	// process alive, like Node exiting once the program completes.
	std::process::exit(0);
}
