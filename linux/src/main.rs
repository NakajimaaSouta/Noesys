//! Puts the Linux program into the two packages that people install:
//!
//! - `noesys_<version>_amd64.deb` for Debian, Ubuntu, Mint and others made from them
//! - `Noesys-<version>-x86_64.AppImage`, one file that runs on any distribution
//!
//! It writes both formats itself, so they can be made on Windows too.
//!
//! Usage: noesys-packages <program> <AppImage runtime> <version> <folder for the packages>

use anyhow::{ensure, Context, Result};
use backhand::compression::Compressor;
use backhand::{FilesystemCompressor, FilesystemWriter, NodeHeader};
use flate2::{write::GzEncoder, Compression};
use std::collections::BTreeSet;
use std::io::Cursor;
use std::path::Path;
use std::time::UNIX_EPOCH;

/// Text files must keep Linux's line endings, or neither the menu nor the shell reads them.
const DESKTOP: &str = include_str!("../noesys.desktop");
const APP_RUN: &str = include_str!("../AppRun");
const CONTROL: &str = include_str!("../control");
const ICON: &[u8] = include_bytes!("../../assets/noesys-256.png");
const LICENSE: &str = include_str!("../../LICENSE");

/// The largest block SquashFS knows: it makes the smallest file.
const BLOCK: u32 = 1024 * 1024;

struct File {
    path: &'static str,
    /// Something to run, rather than to read.
    program: bool,
    data: Vec<u8>,
}

fn file(path: &'static str, program: bool, data: &[u8]) -> File {
    File { path, program, data: data.to_vec() }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [program, runtime, version, folder] = args.as_slice() else {
        anyhow::bail!("usage: noesys-packages <program> <AppImage runtime> <version> <folder for the packages>");
    };
    ensure!(![DESKTOP, APP_RUN, CONTROL].iter().any(|t| t.contains('\r')), "a file in linux/ has Windows line endings");
    let read = |path: &String| std::fs::read(path).with_context(|| format!("reading {path}"));
    // The program's age goes on every file, so the same program always makes the same packages.
    let built = std::fs::metadata(program)?.modified()?.duration_since(UNIX_EPOCH)?.as_secs();
    let files = [
        file("usr/bin/noesys", true, &read(program)?),
        file("usr/share/applications/noesys.desktop", false, DESKTOP.as_bytes()),
        file("usr/share/doc/noesys/copyright", false, LICENSE.replace('\r', "").as_bytes()),
        file("usr/share/icons/hicolor/256x256/apps/noesys.png", false, ICON),
    ];
    let write = |name: String, data: Vec<u8>| -> Result<()> {
        let path = Path::new(folder).join(name);
        std::fs::write(&path, &data).with_context(|| format!("writing {}", path.display()))?;
        println!("Built {} ({:.1} MB)", path.display(), data.len() as f64 / 1e6);
        Ok(())
    };
    write(format!("noesys_{version}_amd64.deb"), deb(&files, version, built)?)?;
    write(format!("Noesys-{version}-x86_64.AppImage"), app_image(files, &read(runtime)?, built)?)
}

/// The folders that the files are in, each after the one that holds it.
fn folders(files: &[File]) -> BTreeSet<&'static str> {
    files.iter().map(|f| f.path).flat_map(|path| path.match_indices('/').map(move |(at, _)| &path[..at])).collect()
}

// ---------------------------------------------------------------- .deb

/// A .deb is an old Unix archive (`ar`) of three files: the format's version, what the
/// package manager should know, and what to install.
fn deb(files: &[File], version: &str, built: u64) -> Result<Vec<u8>> {
    let kilobytes = files.iter().map(|f| f.data.len().div_ceil(1024)).sum::<usize>();
    let control = CONTROL.replace("{version}", version).replace("{size}", &kilobytes.to_string());
    let mut out = b"!<arch>\n".to_vec();
    for (name, data) in [
        ("debian-binary", b"2.0\n".to_vec()),
        ("control.tar.gz", tar_gz(&[file("control", false, control.as_bytes())], built)?),
        ("data.tar.gz", tar_gz(files, built)?),
    ] {
        // Name, age, owner, group, mode and size, in columns of text.
        out.extend(format!("{name:<16}{built:<12}{:<6}{:<6}{:<8}{:<10}`\n", 0, 0, 100644, data.len()).into_bytes());
        out.extend(&data);
        if data.len() % 2 == 1 {
            out.push(b'\n');
        }
    }
    Ok(out)
}

fn tar_gz(files: &[File], built: u64) -> Result<Vec<u8>> {
    let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::best()));
    let mut add = |path: String, mode: u32, kind: tar::EntryType, data: &[u8]| -> Result<()> {
        let mut h = tar::Header::new_ustar();
        // Written by hand: `set_path` drops the "./" that Debian's own packages start with.
        let name = &mut h.as_ustar_mut().context("not a ustar header")?.name;
        ensure!(path.len() < name.len(), "{path} is too long");
        name[..path.len()].copy_from_slice(path.as_bytes());
        h.set_entry_type(kind);
        h.set_mode(mode);
        h.set_mtime(built);
        h.set_uid(0);
        h.set_gid(0);
        h.set_username("root")?;
        h.set_groupname("root")?;
        h.set_size(data.len() as u64);
        h.set_cksum();
        Ok(tar.append(&h, data)?)
    };
    add("./".into(), 0o755, tar::EntryType::Directory, &[])?;
    for folder in folders(files) {
        add(format!("./{folder}/"), 0o755, tar::EntryType::Directory, &[])?;
    }
    for f in files {
        add(format!("./{}", f.path), mode(f), tar::EntryType::Regular, &f.data)?;
    }
    Ok(tar.into_inner()?.finish()?)
}

fn mode(f: &File) -> u32 {
    if f.program { 0o755 } else { 0o644 }
}

// ---------------------------------------------------------------- .AppImage

/// An AppImage is a small program (the "runtime", from the AppImage project) with a file
/// system image right behind it. The runtime mounts the image and starts its `AppRun`.
fn app_image(files: impl IntoIterator<Item = File>, runtime: &[u8], built: u64) -> Result<Vec<u8>> {
    ensure!(runtime.starts_with(b"\x7fELF") && runtime.get(8..11) == Some(b"AI\x02"), "this isn't an AppImage runtime");
    let mut files: Vec<File> = files.into_iter().collect();
    // Desktops look for these at the top.
    files.push(file("AppRun", true, APP_RUN.as_bytes()));
    files.push(file("noesys.desktop", false, DESKTOP.as_bytes()));
    files.push(file("noesys.png", false, ICON));
    files.push(file(".DirIcon", false, ICON));

    let built = u32::try_from(built)?;
    let header = |permissions| NodeHeader { permissions, uid: 0, gid: 0, mtime: built };
    let mut image = FilesystemWriter::default();
    image.set_compressor(FilesystemCompressor::new(Compressor::Gzip, None)?);
    image.set_block_size(BLOCK);
    image.set_time(built);
    image.set_root_mode(0o755);
    for folder in folders(&files) {
        image.push_dir(folder, header(0o755))?;
    }
    for f in files {
        let header = header(mode(&f) as u16);
        image.push_file(Cursor::new(f.data), f.path, header)?;
    }
    let mut out = Cursor::new(Vec::new());
    image.write(&mut out)?;
    Ok([runtime, out.get_ref()].concat())
}
