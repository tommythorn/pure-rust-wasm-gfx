run: riscv_state.riscv
	wasm-pack build --target web --out-dir pkg
	(sleep 5; open http://127.0.0.1:8080)&
	http-server .

%: %.c
	riscv64-elf-gcc -O -march=rv32im -mabi=ilp32 -nostdlib -T link.ld -o $@.elf $@.c
	riscv64-elf-objdump -d $@.elf > $@.dis
	riscv64-elf-objcopy -O binary $@.elf $@.bin
	hexdump -C $@.bin > $@.bin.hex
	cp riscv_state.riscv $@.riscv
	dd if=$@.bin of=$@.riscv bs=1 seek=128 conv=notrunc
	hexdump -C $@.riscv > $@.state.hex

# patch register sp to end of memory 0x8000_0000 + 1 MiB = 0x8010_0000
patch_sp:
	printf '\x00\x00\x10\x80' | dd of=riscv_state.riscv bs=1 seek=8 conv=notrunc
