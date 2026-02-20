#define FB     ((volatile unsigned char*)0x20200000)
#define UARTX  ((volatile int*)0x10100000)
void _start() {
  *UARTX = 'H';
  *UARTX = 'e';
  *UARTX = 'l';
  *UARTX = 'l';
  *UARTX = 'o';
  *UARTX = '\n';
  for (;;)
    for (int i = 0; i < 100000; ++i)
      FB[i] ^= i;
}
