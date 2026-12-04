#![no_main]

use libfuzzer_sys::fuzz_target;

use infinidysk_archive::Format;
use infinidysk_archive::detect;
use infinidysk_archive::rar::{Scanner as RarScanner, Step as RarStep};
use infinidysk_archive::sevenzip::{Reader as SevenZipReader, Step as SevenZipStep};

fuzz_target!(|data: &[u8]| {
    let prefix = data.get(..8).unwrap_or(data);
    match detect(prefix) {
        Some(Format::Rar4 | Format::Rar5) => {
            let mut scanner = RarScanner::new();
            for _ in 0..4096 {
                match scanner.next(0, data) {
                    Ok(RarStep::Need { offset, len }) => {
                        if offset.saturating_add(len) > data.len() as u64 {
                            break;
                        }
                    }
                    Ok(RarStep::Entry(_)) => {}
                    Ok(RarStep::End { .. }) | Ok(RarStep::Key(_)) => break,
                    Err(_) => break,
                }
            }
        }
        Some(Format::SevenZip) => {
            let mut reader = SevenZipReader::new();
            for _ in 0..4096 {
                match reader.next(0, data) {
                    Ok(SevenZipStep::Need { offset, len }) => {
                        if offset.saturating_add(len) > data.len() as u64 {
                            break;
                        }
                    }
                    Ok(SevenZipStep::Done(_)) | Ok(SevenZipStep::Key(_)) => break,
                    Err(_) => break,
                }
            }
        }
        Some(Format::Zip) => {
            let _ = infinidysk_archive::zip::central_directory(data, data.len() as u64);
        }
        None => {}
    }
});
