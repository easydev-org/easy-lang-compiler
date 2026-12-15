// Cross-language ABI: `Result<T,E>` and nullable (`T?`) payloads must survive the wire (binary
// `marshal` codec) AND the JSON codec with their TAG and PAYLOAD intact.
//
// Before the fix, the binary marshaller encoded a Result as a bare discriminant byte (the payload
// was dropped), and the JSON codec turned `Err` into `{"Err":null}` (payload lost, decode -> None).
// A `Result` value now carries `{ ok, payload }`; both codecs encode the tag + the payload against
// the matching arm's type, so an `Err("boom")` stays an `Err("boom")` and `Ok(42)` stays `Ok(42)`
// across the boundary — the family's one error channel is preserved end to end.
extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use easy_lang_frontends::marshal::{decode, encode, roundtrip, Value};
use easy_lang_frontends::{abi, json, schema};
use easy_lang_frontends::types::{Type, TypeEnv};

fn rt_ty() -> Type {
    Type::Result(Box::new(Type::I64), Box::new(Type::Str))
}

fn env() -> TypeEnv {
    schema::parse("struct Dummy { x: i64 }").unwrap()
}

#[test]
fn binary_marshal_result_ok_payload_roundtrips() {
    let e = env();
    let v = Value::Result { ok: true, payload: Box::new(Value::I64(42)) };
    assert_eq!(roundtrip(&e, &rt_ty(), &v).unwrap(), v);
}

#[test]
fn binary_marshal_result_err_payload_roundtrips() {
    let e = env();
    let v = Value::Result { ok: false, payload: Box::new(Value::Str(String::from("boom"))) };
    assert_eq!(roundtrip(&e, &rt_ty(), &v).unwrap(), v);
}

#[test]
fn binary_marshal_result_wire_carries_payload_bytes() {
    // tag(1) + 8-byte payload = 9 bytes, payload bytes present (not tag-only).
    let e = env();
    let mut out = Vec::new();
    encode(&e, &rt_ty(), &Value::Result { ok: true, payload: Box::new(Value::I64(0x0102)) }, &mut out).unwrap();
    assert!(out.len() >= 9, "wire must carry tag + 8-byte payload, got {} bytes", out.len());
    assert_eq!(out[0], 0, "Ok tag = 0");
    let mut pos = 0;
    let back = decode(&e, &rt_ty(), &out, &mut pos).unwrap();
    assert_eq!(back, Value::Result { ok: true, payload: Box::new(Value::I64(0x0102)) });
}

#[test]
fn json_result_err_keeps_payload() {
    let e = env();
    let err = Value::Result { ok: false, payload: Box::new(Value::Str(String::from("boom"))) };
    let j = json::to_string(&e, &rt_ty(), &err).unwrap();
    assert_eq!(j, "{\"Err\":\"boom\"}");
    assert_eq!(json::decode(&e, &rt_ty(), &j).unwrap(), err);
}

#[test]
fn json_result_ok_keeps_payload() {
    let e = env();
    let ok = Value::Result { ok: true, payload: Box::new(Value::I64(42)) };
    let j = json::to_string(&e, &rt_ty(), &ok).unwrap();
    assert_eq!(j, "{\"Ok\":42}");
    assert_eq!(json::decode(&e, &rt_ty(), &j).unwrap(), ok);
}

#[test]
fn result_typed_rpc_reply_roundtrips_via_stub() {
    // A Result-returning RPC: the server encodes the reply, the client decodes it, tag+payload
    // survive for BOTH arms. Uses the same Interface/marshal path the net/cmd servers use.
    use easy_lang_frontends::stub::Interface;
    let e = schema::parse("interface Svc { compute(x: i64) -> Result<i64, str>; }").unwrap();
    let iface = Interface::new(&e, "Svc").unwrap();

    let ok = Value::Result { ok: true, payload: Box::new(Value::I64(99)) };
    let bytes = iface.server_encode_reply(0, Some(&ok)).unwrap();
    let back = iface.client_decode_reply(0, &bytes).unwrap().unwrap();
    assert_eq!(back, ok, "Ok payload crosses the RPC reply");

    let err = Value::Result { ok: false, payload: Box::new(Value::Str(String::from("nope"))) };
    let bytes = iface.server_encode_reply(0, Some(&err)).unwrap();
    let back = iface.client_decode_reply(0, &bytes).unwrap().unwrap();
    assert_eq!(back, err, "Err payload crosses the RPC reply");
}

#[test]
fn optional_payload_roundtrips_binary_and_json() {
    let e = env();
    let opt = Type::Optional(Box::new(Type::I64));
    assert_eq!(roundtrip(&e, &opt, &Value::None).unwrap(), Value::None);
    assert_eq!(roundtrip(&e, &opt, &Value::Some(Box::new(Value::I64(7)))).unwrap(), Value::Some(Box::new(Value::I64(7))));
    let j = json::to_string(&e, &opt, &Value::Some(Box::new(Value::I64(7)))).unwrap();
    assert_eq!(json::decode(&e, &opt, &j).unwrap(), Value::Some(Box::new(Value::I64(7))));
}
