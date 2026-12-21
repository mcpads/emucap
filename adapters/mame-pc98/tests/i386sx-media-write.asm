; Synthetic scratch-disk writes through the PC-98 BIOS (floppy) and IDE (HDD).
bits 16
org 0xc000
cli
xor ax,ax
mov ds,ax
mov es,ax
mov ss,ax
mov sp,0xd000
mov bp,0xe000
mov di,bp
mov ax,0x5aa5
mov cx,512
rep stosw
sti
mov ax,0x5590
mov bx,1024
mov cx,0x0300
mov dx,2
int 0x1b
mov [0x708],ax
pushf
pop ax
mov [0x70a],ax
cli
mov dx,0x430
xor al,al
out dx,al
mov dx,0x64c
mov al,0xe0
out dx,al
mov dx,0x644
mov al,1
out dx,al
mov dx,0x646
mov al,2
out dx,al
xor al,al
mov dx,0x648
out dx,al
mov dx,0x64a
out dx,al
mov dx,0x64e
mov al,0x30
out dx,al
.wait:
in al,dx
test al,0x80
jnz .wait
test al,8
jz .wait
mov si,0xe000
mov dx,0x640
mov cx,256
rep outsw
mov word [0x700],0xaced
cli
hlt
