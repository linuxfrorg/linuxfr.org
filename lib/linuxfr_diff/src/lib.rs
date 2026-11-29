use html_escape::encode_text;
use similar::{ChangeTag, TextDiff};
use std::{slice, str};

pub fn html_diff(was: &str, new: &str) -> String {
    let diff = TextDiff::from_words(was, new);
    let mut out = String::with_capacity(was.len().max(new.len()) + 64);

    for change in diff.iter_all_changes() {
        let escaped = encode_text(change.value());
        match change.tag() {
            ChangeTag::Equal => out.push_str(&escaped),
            ChangeTag::Delete => {
                out.push_str("<del class=\"diff\">");
                out.push_str(&escaped);
                out.push_str("</del>");
            }
            ChangeTag::Insert => {
                out.push_str("<ins class=\"diff\">");
                out.push_str(&escaped);
                out.push_str("</ins>");
            }
        }
    }
    out
}

/// Computes an HTML word diff; the caller must free the returned buffer via `linuxfr_diff_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn linuxfr_html_diff(
    was_ptr: *const u8,
    was_len: usize,
    new_ptr: *const u8,
    new_len: usize,
    out_len: *mut usize,
) -> *mut u8 {
    let was = if was_ptr.is_null() || was_len == 0 {
        ""
    } else {
        let bytes = unsafe { slice::from_raw_parts(was_ptr, was_len) };
        str::from_utf8(bytes).unwrap_or("")
    };
    let new = if new_ptr.is_null() || new_len == 0 {
        ""
    } else {
        let bytes = unsafe { slice::from_raw_parts(new_ptr, new_len) };
        str::from_utf8(bytes).unwrap_or("")
    };

    let mut buf = html_diff(was, new).into_bytes().into_boxed_slice();
    let len = buf.len();
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    if !out_len.is_null() {
        unsafe { *out_len = len };
    }
    ptr
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn linuxfr_diff_free(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        let slice_ptr = std::ptr::slice_from_raw_parts_mut(ptr, len);
        unsafe { drop(Box::from_raw(slice_ptr)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_word_diff_with_html_escaping() {
        let res = html_diff("Linux 5.15 <old>", "Linux 6.12 <new>");
        assert_eq!(
            res,
            "Linux <del class=\"diff\">5.15</del><ins class=\"diff\">6.12</ins> <del class=\"diff\">&lt;old&gt;</del><ins class=\"diff\">&lt;new&gt;</ins>"
        );
    }

    #[test]
    fn ffi_round_trip() {
        let a = "Salut Linux";
        let b = "Salut Rust";
        let mut len = 0usize;
        unsafe {
            let ptr = linuxfr_html_diff(a.as_ptr(), a.len(), b.as_ptr(), b.len(), &mut len);
            let out = str::from_utf8(slice::from_raw_parts(ptr, len)).unwrap().to_owned();
            linuxfr_diff_free(ptr, len);
            assert_eq!(out, "Salut <del class=\"diff\">Linux</del><ins class=\"diff\">Rust</ins>");
        }
    }
}
