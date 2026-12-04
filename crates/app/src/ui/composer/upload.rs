//! Browser-local file admission and preparation. The gate repeats validation before storing.

use crate::ops::{FileIdentity, SendMessage};
use web_sys::js_sys::Uint8Array;
use web_sys::{File, FileList};

const COUNT_MAX: u32 = 4;
const BYTES_MAX: u32 = 448 * 1024;
const NAME_MAX: usize = 128;
const MIME_MAX: usize = 127;

#[derive(Clone)]
pub(super) struct SelectedFile {
    file: File,
    pub(super) name: String,
    mime: String,
    pub(super) bytes: u32,
}

pub(super) fn choose(files: &FileList, selected: &[SelectedFile]) -> Result<Vec<SelectedFile>, String> {
    if files.length() as usize + selected.len() > COUNT_MAX as usize {
        return Err("첨부 파일은 최대 4개까지 선택할 수 있어요.".into());
    }
    let mut total = selected.iter().map(|file| file.bytes).sum::<u32>();
    let mut added = Vec::new();
    for index in 0..files.length() {
        let file = files.get(index).ok_or("선택한 첨부 파일을 읽을 수 없어요.")?;
        let name = file.name();
        if !valid_name(&name) {
            return Err("파일 이름이 올바르지 않아요. 경로 기호 없이 128바이트 이하로 이름을 바꿔 주세요.".into());
        }
        let size = file.size();
        if size < 1.0 || size > f64::from(BYTES_MAX - total) {
            return Err("빈 파일은 첨부할 수 없으며, 첨부 전체는 448 KiB 이하여야 해요.".into());
        }
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "Blob size is an integer in the admitted range")]
        let bytes = size as u32;
        let mut mime = file.type_();
        if !valid_mime(&mime) {
            mime = "application/octet-stream".into();
        }
        total += bytes;
        added.push(SelectedFile { file, name, mime, bytes });
    }
    Ok(added)
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= NAME_MAX
        && !name.ends_with(['.', ' '])
        && !name.chars().any(|c| c.is_control()
            || matches!(c, '/' | '\\' | ':' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

fn valid_mime(mime: &str) -> bool {
    let token = |part: &str| {
        part.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
            && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b))
    };
    mime.len() <= MIME_MAX && mime.split_once('/').is_some_and(|(top, sub)| token(top) && token(sub))
}

pub(super) async fn prepare(mut message: SendMessage, files: Vec<SelectedFile>) -> Result<SendMessage, String> {
    let crypto = web_sys::window().and_then(|window| window.crypto().ok())
        .ok_or("브라우저에서 첨부 파일을 확인할 수 없어요.")?.subtle();
    for selected in files {
        let error = || format!("첨부 파일을 읽을 수 없어요: {}", selected.name);
        let buffer = wasm_bindgen_futures::JsFuture::from(selected.file.array_buffer())
            .await.map_err(|_| error())?;
        let bytes = Uint8Array::new(&buffer);
        if bytes.length() != selected.bytes {
            return Err(error());
        }
        let promise = crypto.digest_with_str_and_buffer_source("SHA-256", &bytes.buffer())
            .map_err(|_| error())?;
        let hash = wasm_bindgen_futures::JsFuture::from(promise).await.map_err(|_| error())?;
        message.encoded_files.push(crate::base64::encode(&bytes.to_vec()));
        message.draft.files.push(FileIdentity {
            name: selected.name,
            mime: selected.mime,
            sha256: crate::base64::encode(&Uint8Array::new(&hash).to_vec()),
        });
    }
    Ok(message)
}
