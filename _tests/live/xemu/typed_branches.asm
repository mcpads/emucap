; Boot in the MCPX reset window, then exercise every short Jcc with controlled EFLAGS.
BITS 16
ORG 0xfe00
start:
    cli
    xor ax,ax
    mov ss,ax
    mov sp,0x7000
%if MODE == 32
    o32 lgdt [cs:gdtr]
    mov eax,cr0
    or eax,1
    mov cr0,eax
    jmp dword 8:protected
align 8
gdt:
    dq 0
    ; Base FFFF0000, limit FFFFFFFF, G=1, D=1, executable.
    dw 0xffff,0
    db 0xff,0x9b,0xcf,0xff
    dq 0x00cf93000000ffff
gdtr: dw $-gdt-1
      dd 0xffff0000 + gdt
BITS 32
protected:
    mov ax,16
    mov ss,ax
    mov esp,0x7000
    mov esi,flags
.trial:
    movzx eax,word [cs:esi]
    push eax
    popfd
%else
    mov si,flags
.trial:
    push word [cs:si]
    popf
%endif
%assign cond 0
%rep 16
    db 0x70+cond, 1  ; jump over one NOP
    nop
    nop
%assign cond cond+1
%endrep
%if MODE == 32
    add esi,2
    cmp esi,flag_end
%else
    add si,2
    cmp si,flag_end
%endif
    jne .trial
    hlt
flags:
%assign i 0
%rep 32
    dw 2 | (i & 1) | ((i & 2) << 1) | ((i & 4) << 4) | ((i & 8) << 4) | ((i & 16) << 7)
%assign i i+1
%endrep
flag_end:
    times 496-($-$$) db 0
BITS 16
    jmp near start
    times 512-($-$$) db 0
