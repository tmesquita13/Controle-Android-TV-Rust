# Controle Android TV (Rust)

Controle remoto minimalista para **Android TV / Google TV** feito em Rust com `egui`/`eframe`, utilizando o protocolo **Android TV Remote v2** (TLS na porta `6466` / pareamento na porta `6467`).

<p align="center">
  <img src="docs/screenshot.png" alt="Controle Android TV" width="352" />
</p>

## Funcionalidades
- **Descoberta na rede local**: busca automática de TVs via portas `6466`/`6467`, `eureka_info`, `SSDP`, `mDNS` e `adb` (`device_name` / `device_info`).
- **Pareamento seguro por PIN**: geração automática de certificado TLS local (`androidtv_cert.pem` / `androidtv_key.pem`) e pareamento via código de 6 caracteres.
- **Navegação pelo teclado do PC**:
  - `Setas` → Mover foco na TV
  - `Enter` → Confirmar / OK
  - `Esc` → Voltar
  - `A-Z` / `0-9` e `Backspace` → Digitação direta e edição de texto
- **Envio de texto para a TV**: barra dedicada (`Digitar texto na TV...`) usando `RemoteImeBatchEdit` (IME) com fallback para `RemoteKeyInject`, enviando confirmação com `Enter`.
- **Bandeja do sistema (System Tray)**: minimizar para a bandeja, restaurar com duplo clique esquerdo e encerrar com clique direito → **Sair**.

## Como compilar e executar
Requisitos:
- [Rust](https://www.rust-lang.org/) (Edition 2021)
- Windows (opcional: `adb` no `PATH` para leitura de `device_name` quando a porta `5555` estiver ativa)

```powershell
cargo build --release
cargo run --release
```

O binário compilado é gerado em `target/release/controle-android-tv.exe`.
