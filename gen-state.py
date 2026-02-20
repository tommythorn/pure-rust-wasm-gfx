#!/usr/bin/env python3
"""
gen-state.py  [output.riscv [code.bin]]

Generates a valid RV32SAVE chunk-format state file.

Without code.bin: produces a blank state (zeroed RAM, all defaults).
With    code.bin: injects the binary at offset 0 of the RAM chunk
                  (i.e. at 0x20000000), with SP = 0x20200000 and
                  VID_BASE = 0x20200000.

Chunk format:
  header:  "RV32SAVE" + version(u32le)
  CPU :    pc(u32le) + x1..x31(u32le each)   = 128 bytes
  VID :    sh_width sh_height sh_base sh_offset frame  (5 × u32le) = 20 bytes
  RAM :    4 MiB flat
"""

import struct, sys

MAGIC       = b"RV32SAVE"
VERSION     = 1
RAM_SIZE    = 4 * 1024 * 1024
RAM_BASE    = 0x2000_0000
FB_BASE     = 0x2020_0000   # 2 MiB into RAM — past code/stack
VID_W, VID_H = 640, 480

def u32(v): return struct.pack("<I", v)

def chunk(tag, payload):
    assert len(tag) == 4
    return tag + struct.pack("<I", len(payload)) + payload

def make_state(code: bytes | None) -> bytes:
    ram = bytearray(RAM_SIZE)
    if code:
        ram[:len(code)] = code

    # CPU: PC=RAM_BASE, x2(sp)=FB_BASE, rest zero
    regs = [0] * 32
    regs[2] = FB_BASE
    cpu_payload = u32(RAM_BASE) + b"".join(u32(regs[i]) for i in range(1, 32))

    # VID: 640×480, base=FB_BASE, offset=0, frame=0
    vid_payload = (u32(VID_W) + u32(VID_H) + u32(FB_BASE) + u32(0) + u32(0))

    out  = MAGIC + u32(VERSION)
    out += chunk(b"CPU ", cpu_payload)
    out += chunk(b"VID ", vid_payload)
    out += chunk(b"RAM ", bytes(ram))
    return out

if __name__ == "__main__":
    outfile = sys.argv[1] if len(sys.argv) > 1 else "riscv_state.riscv"
    code    = open(sys.argv[2], "rb").read() if len(sys.argv) > 2 else None
    data    = make_state(code)
    open(outfile, "wb").write(data)
    print(f"wrote {len(data)} bytes to {outfile}"
          f" (code={len(code)} bytes)" if code else f" (blank)")
