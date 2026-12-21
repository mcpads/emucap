; Read the PC-9801-86 joystick port twice per iteration, then select the other port.
bits 16
org 0
cli
mov ax,0x2600
mov ds,ax
mov ax,0x3000
mov es,ax
cld
xor bx,bx
again:
    mov dx,0x188
    mov al,15
    out dx,al
    add dx,2
    xor al,al
    out dx,al
    sub dx,2
    mov al,14
    out dx,al
    add dx,2
    in al,dx
    mov [bx],al
    inc bl
    in al,dx
    mov [bx],al
    inc bl
    sub dx,2
    mov al,15
    out dx,al
    add dx,2
    mov al,0x40
    out dx,al
    sub dx,2
    mov al,14
    out dx,al
    add dx,2
    in al,dx
    mov [0x200],al
    xor di,di
    mov cx,0x3000
    rep stosb
    jmp again
