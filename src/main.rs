#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! sigmaos-service-isolation — service isolation audit tool.

use service_isolation as lib;
use std::process::ExitCode;

fn usage() -> ! {
    eprintln!("usage: sigmaos-service-isolation <cmd> [args]");
    eprintln!("  audit <unit>          configured isolation vs live namespaces");
    eprintln!("  file <unit-file>      parse isolation directives from file");
    eprintln!("  score <unit-file>     isolation strength score");
    eprintln!("  ns <pid>              dump namespace inodes for a pid");
    std::process::exit(2);
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        usage();
    }
    match args[1].as_str() {
        "audit" if args.len() == 3 => match lib::audit(&args[2]) {
            Some(a) => {
                println!("unit: {}", a.unit);
                println!("pid: {:?}", a.pid);
                if let Some(live) = &a.live {
                    for (ns, unshared) in live {
                        println!(
                            "  ns {ns}: {}",
                            if *unshared { "unshared" } else { "shared" }
                        );
                    }
                }
                let (on, total) = lib::isolation_score(&a.configured);
                println!("isolation directives: {on}/{total} enabled");
                println!("--- findings ---");
                for f in a.findings() {
                    println!("{f}");
                }
                ExitCode::SUCCESS
            }
            None => {
                eprintln!("error: audit failed");
                ExitCode::FAILURE
            }
        },
        "file" if args.len() == 3 => {
            let text = std::fs::read_to_string(&args[2]).unwrap_or_default();
            let name = std::path::Path::new(&args[2])
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unit");
            let p = lib::parse_isolation(name, &text);
            for (k, v) in &p.settings {
                println!("{k}={v}");
            }
            ExitCode::SUCCESS
        }
        "score" if args.len() == 3 => {
            let text = std::fs::read_to_string(&args[2]).unwrap_or_default();
            let name = std::path::Path::new(&args[2])
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unit");
            let p = lib::parse_isolation(name, &text);
            let (on, total) = lib::isolation_score(&p);
            println!("{on}/{total}");
            ExitCode::SUCCESS
        }
        "ns" if args.len() == 3 => match args[2].parse::<u32>() {
            Ok(pid) => match lib::read_ns(pid) {
                Ok(state) => {
                    for (ns, inode) in state.namespaces {
                        println!("{ns}: {inode}");
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    ExitCode::FAILURE
                }
            },
            Err(_) => {
                eprintln!("error: invalid pid");
                ExitCode::FAILURE
            }
        },
        _ => usage(),
    }
}
