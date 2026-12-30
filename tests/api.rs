#![cfg(feature = "zip")]

use std::fs;
use std::path::Path;

#[test]
fn creates_and_extracts_a_zip_through_the_public_api() {
	let tmp = tempfile::tempdir().unwrap();
	let archive = tmp.path().join("project.zip");
	let out = tmp.path().join("extracted");
	let input = Path::new("Cargo.toml");

	assert!(ffzip_rs::compress(&archive, &[input], 2, 10).is_err());
	assert!(!archive.exists());
	ffzip_rs::compress(&archive, &[input], 2, 6).unwrap();
	ffzip_rs::extract(&archive, &out, 2).unwrap();

	assert_eq!(fs::read(input).unwrap(), fs::read(out.join(input)).unwrap());
}

#[test]
fn compresses_and_extracts_directories() {
	let tmp = tempfile::tempdir().unwrap();
	let archive = tmp.path().join("dirs.zip");
	let src = tmp.path().join("project");
	let out = tmp.path().join("out");
	fs::create_dir_all(src.join("empty")).unwrap();
	fs::create_dir_all(src.join("sub")).unwrap();
	fs::write(src.join("a.txt"), b"alpha").unwrap();
	fs::write(src.join("sub/b.txt"), b"beta").unwrap();

	ffzip_rs::compress(&archive, &[src.as_path()], 2, 6).unwrap();
	ffzip_rs::extract(&archive, &out, 2).unwrap();

	let base = out.join(src.strip_prefix(src.ancestors().last().unwrap()).unwrap());
	assert_eq!(fs::read(base.join("a.txt")).unwrap(), b"alpha");
	assert_eq!(fs::read(base.join("sub/b.txt")).unwrap(), b"beta");
	assert!(base.join("empty").is_dir());
}

fn central_directory_offset(bytes: &[u8]) -> usize {
	bytes.windows(4).rposition(|w| w == b"PK\x01\x02").unwrap()
}

#[test]
fn extract_rejects_encrypted_and_symlink_entries() {
	let tmp = tempfile::tempdir().unwrap();
	let archive = tmp.path().join("entry.zip");
	let out = tmp.path().join("out");
	let input = tmp.path().join("file.txt");
	fs::write(&input, b"content").unwrap();
	ffzip_rs::compress(&archive, &[input.as_path()], 1, 6).unwrap();
	let original = fs::read(&archive).unwrap();
	let cd = central_directory_offset(&original);

	let mut encrypted = original.clone();
	encrypted[cd + 8] |= 1;
	fs::write(&archive, &encrypted).unwrap();
	assert!(ffzip_rs::extract(&archive, &out, 1).is_err());

	let mut symlink = original;
	symlink[cd + 5] = 3; // Unix version made by
	symlink[cd + 40] = 0xFF; // S_IFLNK in the upper mode word
	symlink[cd + 41] = 0xA1;
	fs::write(&archive, &symlink).unwrap();
	assert!(ffzip_rs::extract(&archive, &out, 1).is_err());
}
