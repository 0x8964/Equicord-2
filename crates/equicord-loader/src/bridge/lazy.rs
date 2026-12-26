use std::sync::Arc;

use rquickjs::{Array, Ctx, Error, Function, IntoJs, Object, Result, Value as JsValue};

use crate::utils::lazy_json::LazyObject;

const SPLIT_EVENT: usize = 32 << 10;

/// Splits the payload of a large gateway event, so a plugin only pays for the fields it reads.
pub(super) fn split(event: &str, data: &str) -> Option<Arc<LazyObject>> {
    if data.len() < SPLIT_EVENT || event.starts_with("equicord:") {
        return None;
    }
    LazyObject::new(data.into()).map(Arc::new)
}

/// What the prelude's `unfold` takes: `text` tells objects of the same payload from others,
/// `long` lists each long field as key, start and end.
pub(super) fn expose<'js>(ctx: &Ctx<'js>, object: Arc<LazyObject>) -> Result<Object<'js>> {
    let out = Object::new(ctx.clone())?;
    let long = Array::new(ctx.clone())?;
    for (at, field) in object.long.iter().enumerate() {
        long.set(at * 3, field.key.as_str())?;
        long.set(at * 3 + 1, field.span.start as f64)?;
        long.set(at * 3 + 2, field.span.end as f64)?;
    }
    out.set("text", object.text_id() as f64)?;
    out.set("short", object.short.as_str())?;
    out.set("long", long)?;
    let read = move |ctx: Ctx<'js>, key: String| -> Result<JsValue<'js>> {
        let Some(field) = object.field(&key) else {
            return Err(Error::Unknown);
        };
        match object.items(field) {
            Some(items) => expose_all(&ctx, items)?.into_js(&ctx),
            None => object.json(field).into_js(&ctx),
        }
    };
    out.set("read", Function::new(ctx.clone(), read)?)?;
    Ok(out)
}

pub(super) fn expose_all<'js>(ctx: &Ctx<'js>, objects: &[Arc<LazyObject>]) -> Result<Array<'js>> {
    let out = Array::new(ctx.clone())?;
    for (at, object) in objects.iter().enumerate() {
        out.set(at, expose(ctx, object.clone())?)?;
    }
    Ok(out)
}

/// Puts the pieces of the prelude's `fold` together, with the spans taken from `data`.
pub(super) fn join(data: &str, pieces: &Array) -> Result<String> {
    let mut out = String::with_capacity(data.len());
    let mut pieces = pieces.iter::<JsValue>();
    while let Some(piece) = pieces.next().transpose()? {
        if let Some(text) = piece.as_string() {
            out.push_str(&text.to_string()?);
            continue;
        }
        let end = pieces.next().transpose()?.and_then(|end| end.as_number());
        let span = piece
            .as_number()
            .zip(end)
            .and_then(|(start, end)| data.get(start as usize..end as usize));
        out.push_str(span.ok_or(Error::Unknown)?);
    }
    Ok(out)
}
