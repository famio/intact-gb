; A game talking to a Super Game Boy, for tests: asks for two joypads and logs the joypad
; numbers P1 reads as P15 rises ($C000, $C001), sets palettes 0 and 1 and puts palette 1 on
; tiles 2-5 x 3-6, then shows shade 3 everywhere. Sets $C100 to 1 once done.
P1 equ $FF00
LCDC equ $FF40
LY equ $FF44
BGP equ $FF47
    org $100
    nop
    jp main
    org $150
main:
    di
    ld sp, $FFFE
    ld hl, mlt_req
    call send
    ld a, $30
    ldh [P1], a
    ldh a, [P1]
    ld [$C000], a
    ld a, $10
    ldh [P1], a
    ld a, $30
    ldh [P1], a
    ldh a, [P1]
    ld [$C001], a
    ld hl, pal01
    call send
    ld hl, attr_blk
    call send
.vblank:
    ldh a, [LY]
    cp 144
    jr nz, .vblank
    xor a
    ldh [LCDC], a
    ld hl, $8000
    ld b, 16
    ld a, $FF
.tile:
    ld [hl+], a
    dec b
    jr nz, .tile
    ld a, $E4
    ldh [BGP], a
    ld a, $91
    ldh [LCDC], a
    ld a, 1
    ld [$C100], a
.stop:
    jr .stop

; Sends the 16-byte packet at hl.
send:
    xor a
    ldh [P1], a
    ld a, $30
    ldh [P1], a
    ld b, 16
.byte:
    ld a, [hl+]
    ld e, a
    ld d, 8
.bit:
    ld a, $10
    bit 0, e
    jr nz, .one
    ld a, $20
.one:
    ldh [P1], a
    ld a, $30
    ldh [P1], a
    rr e
    dec d
    jr nz, .bit
    dec b
    jr nz, .byte
    ld a, $20
    ldh [P1], a
    ld a, $30
    ldh [P1], a
    ret

mlt_req:
    db $89, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
pal01:
    db $01, $1F, $00, $E0, $03, $00, $7C, $FF, $7F, $10, $42, $08, $21, $00, $7C, 0
attr_blk:
    db $21, 1, 1, 1, 2, 3, 5, 6, 0, 0, 0, 0, 0, 0, 0, 0
