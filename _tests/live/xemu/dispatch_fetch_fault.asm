; This RAM program runs from the reset fixture's real-mode loop at 0000:0700.
; The harness maps pages 0 to 6 and puts a prefix at 0x6fff. The fetch for
; 0x7000 faults before the partially read instruction can dispatch.
bits 16
org 0x700
cli
lgdt [gdtr]
mov eax, cr0
or al, 1
mov cr0, eax
jmp dword 8:protected

bits 32
protected:
mov ax, 0x10
mov ss, ax
mov ds, ax
mov es, ax
mov esp, 0x5f00
lidt [idtr]
mov eax, 0x2000
mov cr3, eax
mov eax, cr0
or eax, 0x80000000
mov cr0, eax
jmp 0x6fff

align 8, db 0
gdt:
dq 0, 0x00cf9a000000ffff, 0x00cf92000000ffff
gdtr:
dw $ - gdt - 1
dd gdt
idtr:
dw 15 * 8 - 1
dd 0x1000
