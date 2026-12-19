// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]
//! SigmaOS-apt-extracttemplates — query a debconf `Templates` index.
//!
//! `apt-extracttemplates [--file PATH|-] <command>`:
//!   names                 list template names
//!   show <name>           show one template
//!   pkg <package>         templates owned by a package
//!
//! Input defaults to stdin when --file is omitted or `-`.

use std::io::Read;
use std::process::ExitCode;

use apt_extracttemplates::Templates;

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("apt-extracttemplates: {msg}");
    ExitCode::FAILURE
}

const USAGE: &str = "usage: apt-extracttemplates [--file PATH|-] <command>\n\
         \n\
         commands:\n\
         \x20 names              list template names\n\
         \x20 show <name>        show a template\n\
         \x20 pkg <package>      templates owned by a package";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn help() -> ! {
    println!("{USAGE}");
    std::process::exit(0);
}

fn print_template(t: &apt_extracttemplates::Template) {
    println!("Template: {}", t.name);
    println!("Package: {}", t.package);
    if let Some(k) = &t.kind {
        println!("Type: {k}");
    }
    if let Some(s) = &t.section {
        println!("Section: {s}");
    }
    if let Some(m) = &t.md5 {
        println!("Description-md5: {m}");
    }
    println!("Description: {}", t.short);
    if !t.long.is_empty() {
        for line in t.long.lines() {
            println!(" {line}");
        }
    }
    println!();
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        help();
    }
    let mut file: Option<String> = None;
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--file" {
            i += 1;
            match args.get(i) {
                Some(p) => file = Some(p.clone()),
                None => usage(),
            }
        } else {
            rest.push(args[i].clone());
        }
        i += 1;
    }
    let (cmd, rest) = match rest.split_first() {
        Some((c, r)) => (c.as_str(), r),
        None => usage(),
    };

    let text = match file.as_deref() {
        Some(path) if path != "-" => match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => return fail(format!("cannot read {path}: {e}")),
        },
        _ => {
            let mut buf = String::new();
            if let Err(e) = std::io::stdin().read_to_string(&mut buf) {
                return fail(format!("cannot read stdin: {e}"));
            }
            buf
        }
    };
    let templates = match Templates::parse(&text) {
        Ok(t) => t,
        Err(e) => return fail(e),
    };

    match cmd {
        "names" => {
            for n in templates.names() {
                println!("{n}");
            }
        }
        "show" => {
            let name = match rest.first() {
                Some(n) => n,
                None => usage(),
            };
            match templates.get(name) {
                Some(t) => print_template(t),
                None => return fail(format!("template not found: {name}")),
            }
        }
        "pkg" => {
            let pkg = match rest.first() {
                Some(p) => p,
                None => usage(),
            };
            for t in templates.by_package(pkg) {
                print_template(t);
            }
        }
        _ => usage(),
    }
    ExitCode::SUCCESS
}
