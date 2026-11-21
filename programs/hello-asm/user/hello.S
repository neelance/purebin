// Minimal static AArch64 Linux program: write a message, exit with code 3.
    .global _start
    .text
_start:
    mov     x0, #1              // fd: stdout
    adr     x1, msg             // buf
    mov     x2, #(msg_end - msg) // count
    mov     x8, #64             // write
    svc     #0

    mov     x0, #3              // status
    mov     x8, #94             // exit_group
    svc     #0

msg:
    .ascii  "Hello from Linux user space!\n"
msg_end:
