; PC-98 BIOS 1Ch software clock and NP21 host-sync command. DS:0 points to this boot sector.
bits 16
org 0
cli
mov ax,cs
mov ds,ax
mov ax,0x2800
mov es,ax
mov bx,0
xor ah,ah
int 0x1c
mov byte [es:0x32],0x7a
poll:
    cmp byte [es:0x30],0
    je poll
    cmp byte [es:0x30],1
    jne read_clock
    mov bx,0x10
    mov ah,1
    int 0x1c
read_clock:
    mov bx,0x20
    xor ah,ah
    int 0x1c
    ; Set NP21W_SWITCH_SYNCCLOCK=1 and issue "changeconfig".
    mov bl,3
    call changeconfig
    mov bl,5
    call changeconfig
    in al,dx
    mov [es:0x33],al
    jmp sync_result
changeconfig:
    mov dx,0x7ed
    xor al,al
    out dx,al
    out dx,al
    mov al,1
    out dx,al
    mov al,bl
    out dx,al
    mov dx,0x7ef
    mov si,command
    mov cx,12
    cld
.send:
    lodsb
    out dx,al
    loop .send
    ret
sync_result:
    xor ax,ax
    mov fs,ax
    mov eax,[fs:0x04f1]
    mov [es:0x28],eax
    mov byte [es:0x30],0
    inc byte [es:0x31]
    jmp poll
command: db 'changeconfig'
times 510-($-$$) db 0
dw 0xaa55
