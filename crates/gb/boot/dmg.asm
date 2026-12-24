; This library's own DMG boot ROM. Build with:
;   cargo run -p sm83-asm -- crates/gb/boot/dmg.asm crates/gb/boot/dmg.bin

NR11 equ $FF11
NR12 equ $FF12
NR13 equ $FF13
NR14 equ $FF14
NR50 equ $FF24
NR51 equ $FF25
NR52 equ $FF26
LCDC equ $FF40
SCY  equ $FF42
LY   equ $FF44
BGP  equ $FF47
BOOT equ $FF50

LOGO        equ $0104
LOGO_END    equ $0134
CHECKSUM    equ $014D
FIRST_TILE  equ $8010
TOP_ROW     equ $9904
BOTTOM_ROW  equ $9924
MARK_CELL   equ $9910
MARK_TILE   equ 25
SCROLL_FROM equ 80
VBLANK_LINE equ 144
NOTE_LOW    equ $783
NOTE_HIGH   equ $7AC

start:
    ld sp, $FFFE

    xor a
    ld hl, $9FFF
.clear:
    ld [hl-], a
    bit 7, h
    jr nz, .clear

    ld a, $80
    ldh [NR52], a
    ldh [NR11], a
    ld a, $F3
    ldh [NR12], a
    ldh [NR51], a
    ld a, $77
    ldh [NR50], a

    ld de, LOGO
    ld hl, FIRST_TILE
.logo:
    ld a, [de]
    call double
    ld a, [de]
    swap a
    call double
    inc de
    ld a, e
    cp low(LOGO_END)
    jr nz, .logo

    ld de, mark
    ld b, 8
.mark:
    ld a, [de]
    inc de
    ld [hl+], a
    inc hl
    dec b
    jr nz, .mark

    ld a, 1
    ld hl, TOP_ROW
    call row
    ld hl, BOTTOM_ROW
    call row
    ld a, MARK_TILE
    ld [MARK_CELL], a

    ld a, $FC
    ldh [BGP], a
    ld a, SCROLL_FROM
    ldh [SCY], a
    ld a, $91
    ldh [LCDC], a
.scroll:
    call frame
    ldh a, [SCY]
    dec a
    ldh [SCY], a
    jr nz, .scroll

    ld a, low(NOTE_LOW)
    ldh [NR13], a
    ld a, $80 | high(NOTE_LOW)
    ldh [NR14], a
    ld b, 8
    call frames
    ld a, low(NOTE_HIGH)
    ldh [NR13], a
    ld a, $80 | high(NOTE_HIGH)
    ldh [NR14], a
    ld b, 40
    call frames

    ; Games may read H and C, which the real boot ROM leaves set unless the checksum is 0.
    ld a, [CHECKSUM]
    and a
    ld bc, $0180
    jr z, .flags
    ld c, $B0
.flags:
    push bc
    pop af
    ld bc, $0013
    ld de, $00D8
    ld hl, $014D
    jr handover

; Writes the high nibble of a as two tile rows, each pixel doubled.
double:
    ld c, a
    ld b, 4
.pixel:
    add a, a
    add a, a
    sla c
    jr nc, .next
    or 3
.next:
    dec b
    jr nz, .pixel
    ld [hl+], a
    inc hl
    ld [hl+], a
    inc hl
    ret

; Writes tile numbers a to a + 11 from hl, leaving a past the last.
row:
    ld b, 12
.tile:
    ld [hl+], a
    inc a
    dec b
    jr nz, .tile
    ret

frames:
    call frame
    dec b
    jr nz, frames
    ret

frame:
    ldh a, [LY]
    cp VBLANK_LINE
    jr z, frame
.wait:
    ldh a, [LY]
    cp VBLANK_LINE
    jr nz, .wait
    ret

mark:
    db %00111100
    db %01000010
    db %10111001
    db %10100101
    db %10111001
    db %10100101
    db %01000010
    db %00111100

    ; Unmapping must be the last instruction, so the next fetch is the cartridge's $0100.
    org $FC
handover:
    ld a, 1
    ldh [BOOT], a
    assert @ == $100, "the boot ROM must fill exactly 256 bytes"
