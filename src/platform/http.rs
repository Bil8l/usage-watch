#[cfg(windows)]
pub use crate::win32::http::{
    download_to_file, json_request, request, DownloadResult, HttpRequest, HttpResponse,
};

#[cfg(not(windows))]
pub use crate::platform::unix::http::{
    download_to_file, json_request, request, DownloadResult, HttpRequest, HttpResponse,
};
