run:
	wasm-pack build --target web --out-dir pkg
	http-server .
