use sm83_asm::{Error, assemble};

fn error(source: &str) -> Error {
    assemble(source).expect_err("should not assemble")
}

#[test]
fn labels_resolve_forwards_and_backwards() {
    let source = "
start:
    jr end
.loop:
    dec a
    jr nz, .loop
end:
    jp start.loop
";
    assert_eq!(
        assemble(source).unwrap(),
        [0x18, 0x03, 0x3D, 0x20, 0xFD, 0xC3, 0x02, 0x00]
    );
}

#[test]
fn local_labels_belong_to_the_global_before_them() {
    let source = "
a1:
.x: nop
b1:
.x: nop
    dw a1.x, b1.x
";
    assert_eq!(assemble(source).unwrap(), [0, 0, 0, 0, 1, 0]);
}

#[test]
fn constants_and_expressions() {
    let source = "
BASE equ $8000
TILE equ 16
    dw BASE + 3 * TILE, (1 << 4) | %0101
    db high(BASE), low($1234), -1, ~0 & $F0, !0, 7 % 4, 9 / 2, $F0 >> 4 ^ 1
    db 1 + 1 == 2, 3 != 3, 1 < 2, 2 <= 1, 2 > 1, 1 >= 1
    db %11, 7%2
";
    assert_eq!(
        assemble(source).unwrap(),
        [
            0x30, 0x80, 0x15, 0x00, 0x80, 0x34, 0xFF, 0xF0, 1, 3, 4, 0x0E, 1, 0, 1, 0, 1, 1, 3, 1
        ]
    );
}

#[test]
fn data_directives() {
    let source = "
    db \"Hi\", 0
    ds 2, $AA
    org 8
    db @
";
    assert_eq!(
        assemble(source).unwrap(),
        [b'H', b'i', 0, 0xAA, 0xAA, 0, 0, 0, 8]
    );
}

#[test]
fn assert_checks_layout() {
    assert!(assemble("nop\nassert @ == 1").is_ok());
    let e = error("nop\nnop\nassert @ == 1, \"one byte only\"");
    assert_eq!(e.line, 3);
    assert_eq!(e.message, "assertion failed: one byte only");
}

#[test]
fn errors_name_the_line() {
    let e = error("nop\n  jr far\n  ds 200\nfar:");
    assert_eq!(e.line, 2);
    assert!(e.message.contains("outside -128..127"), "{}", e.message);

    assert_eq!(error("x:\nx:").message, "`x` is defined twice");
    assert_eq!(
        error("  ld a, missing").message,
        "`missing` is not defined here"
    );
    assert_eq!(
        error("  ld [hl], [hl]").message,
        "`ld [hl], [hl]` does not exist"
    );
    assert_eq!(error("  jp [hl]").message, "invalid operands for `jp`");
    assert_eq!(error("  mov a, b").message, "unknown instruction `mov`");
    assert_eq!(error("  ld a, 256").message, "256 does not fit in a byte");
    assert_eq!(
        error("  ldh a, [$1234]").message,
        "`ldh` address 0x1234 is outside $FF00-$FFFF"
    );
    assert_eq!(
        error("  rst 3").message,
        "`rst` target 0x3 is not one of $00, $08 .. $38"
    );
    assert_eq!(error("  bit 8, a").message, "bit number 8 is outside 0..7");
    assert_eq!(
        error(".x: nop").message,
        "local label `.x` has no global label before it"
    );
    assert_eq!(error("  ds n\nn equ 1").message, "`n` is not defined here");
    let e = error("  org 2\n  org 1");
    assert_eq!(
        (e.line, e.message.as_str()),
        (2, "`org` moves back from 0x0002")
    );
    assert_eq!(
        error("  nop\n  ds $7FFFFFFFFFFFFFFF").message,
        "output runs past $FFFF"
    );
    assert!(error("  ld a, (5)").message.contains("`[ ]`"));
    assert_eq!(
        error("b: nop").message,
        "`b` is a register or condition name"
    );
    assert_eq!(
        error("NZ equ 1").message,
        "`NZ` is a register or condition name"
    );
    assert!(error("g.x: nop").message.contains("cannot contain `.`"));
}

#[test]
fn percent_is_binary_where_a_value_goes() {
    assert_eq!(
        assemble("  db %101, 10 %10, 10%3, 10 % 3, (%11), 7%11").unwrap(),
        [5, 0, 1, 1, 3, 7]
    );
    assert_eq!(assemble("  ld a, (1 + 2) * 2").unwrap(), [0x3E, 6]);
}
