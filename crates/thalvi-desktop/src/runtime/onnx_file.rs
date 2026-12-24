//! Writes tiny ONNX models, so a test can load one of any shape without downloading it.

/// ONNX's numbers for the element types the models take and give.
pub(crate) const FLOATS: i64 = 1;
pub(crate) const INT32S: i64 = 6;
pub(crate) const INT64S: i64 = 7;

fn varint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let byte = u8::try_from(value & 0x7f).unwrap_or_default();
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn bytes_field(field: u32, bytes: &[u8], out: &mut Vec<u8>) {
    varint(u64::from(field) << 3 | 2, out);
    varint(bytes.len() as u64, out);
    out.extend_from_slice(bytes);
}

fn str_field(field: u32, value: &str, out: &mut Vec<u8>) {
    bytes_field(field, value.as_bytes(), out);
}

fn int_field(field: u32, value: i64, out: &mut Vec<u8>) {
    varint(u64::from(field) << 3, out);
    varint(value.cast_unsigned(), out);
}

/// An input or output of a graph; a dimension of -1 is left open.
pub(crate) fn value_info(name: &str, elements: i64, dims: &[i64]) -> Vec<u8> {
    let mut shape = Vec::new();
    for dim in dims {
        let mut dimension = Vec::new();
        if *dim != -1 {
            int_field(1, *dim, &mut dimension);
        }
        bytes_field(1, &dimension, &mut shape);
    }
    let mut tensor = Vec::new();
    int_field(1, elements, &mut tensor);
    bytes_field(2, &shape, &mut tensor);
    let mut ty = Vec::new();
    bytes_field(1, &tensor, &mut ty);
    let mut info = Vec::new();
    str_field(1, name, &mut info);
    bytes_field(2, &ty, &mut info);
    info
}

pub(crate) fn attribute_ints(name: &str, values: &[i64]) -> Vec<u8> {
    let mut packed = Vec::new();
    for value in values {
        varint(value.cast_unsigned(), &mut packed);
    }
    let mut attribute = Vec::new();
    str_field(1, name, &mut attribute);
    bytes_field(8, &packed, &mut attribute);
    int_field(20, 7, &mut attribute);
    attribute
}

pub(crate) fn attribute_int(name: &str, value: i64) -> Vec<u8> {
    let mut attribute = Vec::new();
    str_field(1, name, &mut attribute);
    int_field(3, value, &mut attribute);
    int_field(20, 2, &mut attribute);
    attribute
}

pub(crate) fn node(op: &str, inputs: &[&str], output: &str, attributes: &[Vec<u8>]) -> Vec<u8> {
    let mut node = Vec::new();
    for input in inputs {
        str_field(1, input, &mut node);
    }
    str_field(2, output, &mut node);
    str_field(4, op, &mut node);
    for attribute in attributes {
        bytes_field(5, attribute, &mut node);
    }
    node
}

/// A node that gives `values` whatever the model is asked.
pub(crate) fn constant(output: &str, dims: &[i64], values: &[f32]) -> Vec<u8> {
    let mut tensor = Vec::new();
    for dim in dims {
        int_field(1, *dim, &mut tensor);
    }
    int_field(2, FLOATS, &mut tensor);
    let raw: Vec<u8> = values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    bytes_field(9, &raw, &mut tensor);
    let mut attribute = Vec::new();
    str_field(1, "value", &mut attribute);
    bytes_field(5, &tensor, &mut attribute);
    int_field(20, 4, &mut attribute);
    node("Constant", &[], output, &[attribute])
}

pub(crate) fn model(
    nodes: &[Vec<u8>],
    inputs: &[Vec<u8>],
    outputs: &[Vec<u8>],
    metadata: &[(&str, usize)],
) -> Vec<u8> {
    let mut graph = Vec::new();
    for node in nodes {
        bytes_field(1, node, &mut graph);
    }
    str_field(2, "test", &mut graph);
    for input in inputs {
        bytes_field(11, input, &mut graph);
    }
    for output in outputs {
        bytes_field(12, output, &mut graph);
    }
    let mut opset = Vec::new();
    int_field(2, 7, &mut opset);
    let mut model = Vec::new();
    int_field(1, 7, &mut model);
    bytes_field(7, &graph, &mut model);
    bytes_field(8, &opset, &mut model);
    for (key, value) in metadata {
        let mut entry = Vec::new();
        str_field(1, key, &mut entry);
        str_field(2, &value.to_string(), &mut entry);
        bytes_field(14, &entry, &mut model);
    }
    model
}
