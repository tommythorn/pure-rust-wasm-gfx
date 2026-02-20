#include "prelude.h"

int main(int c, char **v) {    
    puts("Welcome to ");
    cursor_fg = 192;
    cursor_bg = 0;
    puts("RV32IM on WASM");
    cursor_fg = 255;
    cursor_bg = 0;
    puts(" demo ver 4\n\nPlease type something ('!' prints a list of numbers: ");

    for (;;) {
      int c = getchar();
      if (c == '!') {
	for (int i = 1; i < 100000; i += i+1) {
	  console_putint(i);
	  putchar('\n');
	}
      }
      putchar(c);
    }
}
