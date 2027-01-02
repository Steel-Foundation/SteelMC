use std::sync::Arc;

use anyhow::ensure;

use steel_utils::locks::SyncMutex;

use super::*;
use crate::{TestLoader, TestRunner};

static SUMMARY_LOCK: SyncMutex<()> = SyncMutex::new(());

#[test]
fn implemented_items_include_base_items_and_block_item_aliases() {
    crate::init();
    let blocks: FxHashSet<_> = get_implemented_blocks().into_iter().collect();
    let items: FxHashSet<_> = get_implemented_items().into_iter().collect();
    for id in [
        "minecraft:stick",
        "minecraft:carrot",
        "minecraft:cocoa_beans",
        "minecraft:glow_berries",
        "minecraft:oak_door",
        "minecraft:torch",
        "minecraft:lily_pad",
        "minecraft:scaffolding",
    ] {
        assert!(items.contains(id), "Missing {id}");
    }
    for id in ["minecraft:glass", "minecraft:frogspawn"] {
        assert_eq!(
            items.contains(id),
            blocks.contains(id),
            "Block-item gating mismatch for {id}"
        );
    }
}

#[test]
#[ignore = "needs FlintBenchmark tests (TEST_PATH); run with --ignored"]
fn test_run_flint_selected() -> Result<()> {
    let _summary_guard = SUMMARY_LOCK.lock();
    let cfg = load_suite_config()?;
    let loader = TestLoader::new(&cfg.test_path(), true)?;
    run_suite(&cfg, &loader, collect_filtered_paths(&loader, &cfg)?)
}

#[test]
#[ignore = "needs FlintBenchmark tests (TEST_PATH); run with --ignored"]
fn test_run_all_flint_benchmarks() -> Result<()> {
    let _summary_guard = SUMMARY_LOCK.lock();
    let cfg = load_suite_config()?;
    let loader = TestLoader::new(&cfg.test_path(), true)?;
    run_suite(&cfg, &loader, loader.collect_all_test_files()?)
}

fn load_suite_config() -> Result<FlintConfig> {
    match fs::remove_file("log/flint_summary.json") {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("Could not remove the previous Flint summary"),
    }
    crate::init();
    init_env()?;
    load_config()
}

fn run_suite(cfg: &FlintConfig, loader: &TestLoader, paths: Vec<PathBuf>) -> Result<()> {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use flint_core::TestSpecLoadResult;
    use flint_core::results::TestResult;

    ensure!(
        !paths.is_empty(),
        "No Flint tests selected in {}",
        cfg.test_path().display()
    );
    let specs = loader.load_specs(&paths, false)?;
    let runner = TestRunner::new(Arc::new(SteelAdapter));
    let mut results = Vec::with_capacity(specs.len());
    for spec in &specs {
        match spec {
            TestSpecLoadResult::Loaded(spec) => {
                let Ok(result) = catch_unwind(AssertUnwindSafe(|| runner.run_test(spec))) else {
                    // The panic hook reports the cause. Stop using the engine after an unexpected panic.
                    let mut result =
                        TestResult::new(&spec.name).with_failure_reason("Flint test panicked");
                    result.minecraft_ids.clone_from(&spec.minecraft_ids);
                    results.push(result);
                    break;
                };
                results.push(result);
            }
            TestSpecLoadResult::Skipped { spec, reason } => {
                results.push(TestResult::skipped(&spec.name, reason));
            }
        }
    }
    let summary = TestSummary::from_results(results);
    summary.print_concise_summary();
    save_summary(&summary)?;
    print_failure_urls(&specs, &paths, &summary, cfg);
    for result in &summary.results {
        if !result.skipped
            && let Some(reason) = &result.failure_reason
        {
            eprintln!("error: {}: {reason}", result.test_name);
        }
    }
    ensure!(
        summary.total_tests > summary.skipped_tests,
        "No Flint tests executed"
    );
    ensure!(summary.failed_tests == 0, "Flint tests failed");
    Ok(())
}
