STATE_SIZE = $(shell echo $$((160 + 4 * 1024 * 1024)))

run: riscv_state.riscv
	wasm-pack build --target web --out-dir pkg
	(sleep 5; open http://127.0.0.1:8080)&
	http-server .

# Generate a blank template state file:
#   bytes   0-15  : video shadow regs (width=640, height=480, base=0x20200000, offset=0)
#   bytes  16-31  : frame counter + 12 bytes reserved (all zero)
#   bytes  32-35  : PC = 0x20000000
#   bytes  36-39  : x1 = 0
#   bytes  40-43  : x2 (sp) = 0x20200000  (top of code/stack region)
#   bytes  44-159 : x3..x31 = 0
#   bytes 160+    : RAM (4 MiB, zeroed)
riscv_state.riscv:
	dd if=/dev/zero of=$@ bs=1 count=$(STATE_SIZE) 2>/dev/null
	# VID_WIDTH  = 640 = 0x00000280
	printf '\x80\x02\x00\x00' | dd of=$@ bs=1 seek=0  conv=notrunc 2>/dev/null
	# VID_HEIGHT = 480 = 0x000001E0
	printf '\xe0\x01\x00\x00' | dd of=$@ bs=1 seek=4  conv=notrunc 2>/dev/null
	# VID_BASE   = 0x20200000 (2 MiB into RAM, past code/stack)
	printf '\x00\x00\x20\x20' | dd of=$@ bs=1 seek=8  conv=notrunc 2>/dev/null
	# PC         = 0x20000000
	printf '\x00\x00\x00\x20' | dd of=$@ bs=1 seek=32 conv=notrunc 2>/dev/null
	# SP (x2)    = 0x20200000
	printf '\x00\x00\x20\x20' | dd of=$@ bs=1 seek=40 conv=notrunc 2>/dev/null

# Compile a C demo, inject its binary into a copy of the template state,
# and patch VID_BASE + SP to match.
%: %.c riscv_state.riscv
	riscv64-elf-gcc -O -march=rv32im -mabi=ilp32 -nostdlib -T link.ld -o $@.elf $@.c
	riscv64-elf-objdump -d $@.elf > $@.dis
	riscv64-elf-objcopy -O binary $@.elf $@.bin
	hexdump -C $@.bin > $@.bin.hex
	cp riscv_state.riscv $@.riscv
	# Inject code binary at byte 160 (start of RAM in state file)
	dd if=$@.bin of=$@.riscv bs=1 seek=160 conv=notrunc 2>/dev/null
	hexdump -C $@.riscv > $@.state.hex
