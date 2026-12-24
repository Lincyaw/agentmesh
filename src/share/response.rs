use super::{ApiResult, Failure, INVALID, blobs, items::Download, store::Store};
use futures::stream;
use http::{Response, StatusCode, header};
use http_body_util::{BodyExt, Full, StreamBody, combinators::UnsyncBoxBody};
use hyper::body::{Bytes, Frame};
use serde_json::{Value, json};
use std::io;

pub(super) type Reply = Response<UnsyncBoxBody<Bytes, io::Error>>;

pub(super) fn body(mime: &'static str, value: impl Into<Bytes>) -> Reply {
    let mut res = Response::new(
        Full::new(value.into())
            .map_err(|e| match e {})
            .boxed_unsync(),
    );
    res.headers_mut()
        .insert(header::CONTENT_TYPE, http::HeaderValue::from_static(mime));
    res
}

pub(super) fn json(value: Value) -> Reply {
    body("application/json", value.to_string())
}

pub(super) fn finish(result: ApiResult<Reply>) -> Reply {
    let mut res = result.unwrap_or_else(|Failure(status, message)| {
        let mut error = json(json!({"error":message}));
        *error.status_mut() = status;
        error
    });
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    h.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    h.insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    h.insert(header::CONTENT_SECURITY_POLICY,
        "default-src 'self'; img-src 'self' blob:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'".parse().unwrap());
    res
}

pub(super) fn redirect(url: String) -> ApiResult<Reply> {
    let mut res = body("text/plain", "");
    *res.status_mut() = StatusCode::FOUND;
    res.headers_mut()
        .insert(header::LOCATION, url.parse().map_err(|_| INVALID)?);
    Ok(res)
}

pub(super) fn qr(link: String) -> ApiResult<Reply> {
    let svg = qrcode::QrCode::new(link)
        .map_err(|_| INVALID)?
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(200, 200)
        .build();
    Ok(body("image/svg+xml", svg))
}

pub(super) fn download(store: Store, item: String, data: Download) -> ApiResult<Reply> {
    let file = match data {
        Download::Raw(text) => return Ok(body("text/plain; charset=utf-8", text)),
        Download::File(file) => file,
    };
    // Never render uploaded HTML, XML or SVG under the origin holding owner credentials.
    let (mime, disposition) = match file
        .name
        .rsplit_once('.')
        .map(|(_, s)| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => ("image/png", "inline"),
        Some("jpg" | "jpeg") => ("image/jpeg", "inline"),
        Some("webp") => ("image/webp", "inline"),
        Some("gif") => ("image/gif", "inline"),
        _ => ("application/octet-stream", "attachment"),
    };
    let name: String = url::form_urlencoded::byte_serialize(file.name.as_bytes()).collect();
    let length = file.size;
    let chunks = stream::try_unfold(
        (store, item, file.id, 0i64),
        move |(store, item, id, start)| async move {
            if start >= length {
                return Ok::<_, io::Error>(None);
            }
            let (data, item, id) = store
                .call(move |db| Ok((blobs::chunk(db, &item, &id, start)?, item, id)))
                .await
                .map_err(|_| io::Error::other("attachment unavailable"))?;
            let next = start + data.len() as i64;
            Ok(Some((Frame::data(data), (store, item, id, next))))
        },
    );
    Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, length)
        .header(
            header::CONTENT_DISPOSITION,
            format!(
                "{disposition}; filename*=UTF-8''{}",
                name.replace('+', "%20")
            ),
        )
        .body(StreamBody::new(chunks).boxed_unsync())
        .map_err(|_| INVALID)
}
