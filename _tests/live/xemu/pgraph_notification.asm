; Generated reset firmware transfers control to physical 0x700.
bits 16
org 0x700
cli
lgdt [gdtr]
mov eax, cr0
or al, 1
mov cr0, eax
jmp dword 8:protected_mode
align 8
gdt:
    dq 0, 0x00cf9a000000ffff, 0x00cf92000000ffff
gdtr: dw $ - gdt - 1
      dd gdt
idtr: dw 0x33 * 8 + 7
      dd 0x2000

bits 32
%macro pcicfg 2
    mov dx, 0xcf8
    mov eax, %1
    out dx, eax
    mov dx, 0xcfc
    mov eax, %2
    out dx, eax
%endmacro
protected_mode:
    mov ax, 16
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov esp, 0x6000
    ; Expose NV2A BAR0 through the AGP bridge, and route PIRQC to IRQ3.
    pcicfg 0x8000f018, 0x00010100
    pcicfg 0x8000f020, 0xfdf0fd00
    pcicfg 0x8000f004, 0x00000006
    pcicfg 0x80010010, 0xfd000000
    pcicfg 0x80010004, 0x00000006
    pcicfg 0x80000868, 0x00031000
    mov al, 0x11
    out 0x20, al
    out 0xa0, al
    mov al, 0x30
    out 0x21, al
    mov al, 0x38
    out 0xa1, al
    mov al, 4
    out 0x21, al
    mov al, 2
    out 0xa1, al
    mov al, 1
    out 0x21, al
    out 0xa1, al
%ifdef PIC_MASKED
    mov al, 0xff
%else
    mov al, 0xf7
%endif
    out 0x21, al
    mov al, 0xff
    out 0xa1, al
    mov word [0x2000 + 0x33*8], handler
    mov dword [0x2000 + 0x33*8 + 2], 0x8e000008
    mov word [0x2000 + 0x33*8 + 6], 0
    lidt [idtr]
    ; A guest DMA object points to RAM 0x3000, containing NV097 method 0x100.
    mov dword [0xfd700000], 0
    mov dword [0xfd700004], 0xfff
    mov dword [0xfd700008], 0x3000
    mov dword [0x3000], 0x40100
    mov dword [0x3004], 2
    mov dword [0xfd002504], 1
    mov dword [0xfd003204], 0x100
    mov dword [0xfd003280], 1
    mov dword [0xfd400144], 0x10000
    mov dword [0xfd400160], 0x97
    mov dword [0xfd400720], 1
    mov dword [0xfd003200], 1
    mov dword [0xfd003250], 1
    mov dword [0xfd003220], 1
    mov dword [0xfd400140], 0x100000
    mov dword [0xfd000140], 1
%ifdef PIC_OVERLAP
    ; Send SMBus and AGP PIRQC to master PIC 3, with PIC delivery masked.
    pcicfg 0x80000864, 0x00000300
    pcicfg 0x80000914, 0x0000c001
    pcicfg 0x80000904, 1
    mov dx, 0xc002
    mov al, 0x10
    out dx, al
    mov dx, 0xc000
    out dx, al
%endif
    sti
    jmp start_submission
times 0xc00 - ($-$$+0x700) db 0
start_submission:
    mov dword [0xfd800040], 8
%ifdef PIC_DELAY_UNMASK
    ; Wait until the PCI status register reports INTx before unmasking IRQ3.
    mov dx, 0xcf8
    mov eax, 0x80010004
    out dx, eax
    mov dx, 0xcfc
.wait:
    in eax, dx
    test eax, 0x00080000
    jz .wait
    mov al, 0xf7
    out 0x21, al
%endif
idle:
    hlt
    jmp idle
times 0xc40 - ($-$$+0x700) db 0
handler:
    mov eax, [0xfd400708]
    mov [0x650], eax
    mov eax, [0xfd400100]   ; PGRAPH_INTR before clearing the notification
    mov [0x664], eax
    mov al, 0x0b            ; OCW3 selects the master in-service register
    out 0x20, al
    in al, 0x20
    mov [0x668], al
    mov dword [0xfd400100], 0x100000
    mov al, 0x20
    out 0x20, al
    ; Preserve the actual CPU interrupt-return frame for host-side comparison.
    mov eax, [esp]
    mov [0x654], eax
    mov eax, [esp + 4]
    mov [0x658], eax
    mov eax, [esp + 8]
    mov [0x65c], eax
    inc dword [0x660]
    iretd
