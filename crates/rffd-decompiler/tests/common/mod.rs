use rffd_core::abc::{Abc, Exception};

pub fn abc(code: &[u8], exceptions: &[Exception]) -> Vec<u8> {
    let mut bytes = vec![16, 0, 46, 0, 0, 0, 0, 10];
    for s in [
        "work", "int", "n", "trace", "answer", "Error", "failure", "foo", "XML",
    ] {
        bytes.push(s.len() as u8);
        bytes.extend_from_slice(s.as_bytes());
    }
    bytes.extend_from_slice(&[2, 0x16, 0, 0, 11]);
    for i in 1..=9 {
        bytes.extend_from_slice(&[7, 1, i]);
    }
    bytes.extend_from_slice(&[
        0x0d, 1, 8, // @foo
        1, 1, 2, 2, 1, 128, 3, // work(n:int):int
        0, 0, 0, // metadata, classes, scripts
        1, 0, 8, 4, 0, 4,
    ]);
    let mut n = code.len();
    while n >= 128 {
        bytes.push(128 | (n as u8 & 127));
        n >>= 7;
    }
    bytes.push(n as u8);
    bytes.extend_from_slice(code);
    bytes.push(exceptions.len() as u8);
    for e in exceptions {
        bytes.extend_from_slice(&[
            e.from as u8,
            e.to as u8,
            e.target as u8,
            e.ty as u8,
            e.name as u8,
        ]);
    }
    bytes.push(0);
    bytes
}

pub fn lift(code: &[u8]) -> rffd_decompiler::Result<rffd_decompiler::MethodIr> {
    let bytes = abc(code, &[]);
    let abc = Abc::parse(&bytes)?;
    rffd_decompiler::lift_avm2(&abc, 0, &mut rffd_decompiler::Budget::default())
}
