# Boostora

**Boostora** é um Game Booster open-source, ultraleve e 100% transparente para Windows, escrito em **Rust**, com foco em **zero-overhead durante o jogo**, **rollback transacional** e **diagnóstico assistido por IA local opcional**.

Desenvolvido pela **CodeNext**.

## Arquitetura

```text
├── profiles/        # Perfis declarativos (.toml) partilháveis pela comunidade
├── crates/
│   ├── boostora-common/   # Tipos partilhados (IPC, topologia de CPU, perfis TOML, anti-cheat)
│   ├── boostora-daemon/   # Motor em Rust puro (APIs Windows, rollback, Named Pipe IPC)
│   └── boostora-ai/       # Diagnóstico offline (heurísticas, Ollama e backend opcional GGUF)
└── src-tauri/       # Interface desktop Tauri v2 (HTML/CSS/JS sem frameworks pesados)
```

## Funcionalidades

- Perfis por jogo com isolamento de núcleos P/E, prioridade e timer; todas as apps de fundo vão para os núcleos livres.
- Perfis criados automaticamente para jogos da Steam, Epic, GOG, Ubisoft Connect, EA App e Xbox.
- Overlay no jogo, atalho global para limpar RAM (configurável) e ícone na bandeja.
- IA local com [Ollama](https://ollama.com) (llama3.2:3b por omissão; modelos maiores opcionais).
- Atualizações in-app com verificação SHA-256, temas, EN/PT.

## Garantias de Segurança e Desempenho

- **Anti-cheat — risco baixo, não nulo:** o boost nunca injeta DLLs, nunca instala hooks e nunca abre handles `PROCESS_VM_READ`/`PROCESS_VM_WRITE`; usa só APIs oficiais do Windows (`GetLogicalProcessorInformationEx`, `SetProcessAffinityMask`, `SetPriorityClass`, `SetProcessInformation`, `NtSetTimerResolution`, `PowerSetActiveScheme`). Mesmo assim, anti-cheats de kernel (Vanguard, alguns EAC/BattlEye) podem recusar a alteração ou estranhá-la; nesse caso falha com aviso no log e o jogo não é afetado. Em jogos online com anti-cheat, usa apenas o boost normal.
- **Camadas gráficas opcionais (DXVK / dgVoodoo2):** só por ação do utilizador, jogo a jogo. Copiam DLLs para a pasta do `.exe` (DXVK: `d3d9`, `d3d10core`, `d3d11`, `dxgi`; dgVoodoo2, só 32 bits: `DDraw`, `D3DImm`, `D3D8`). O pacote oficial é descarregado do GitHub numa versão fixada e verificado por SHA-256; ficheiros existentes são guardados em `boostora_backup_*` e a remoção só apaga o que o Boostora instalou e que não foi alterado. A instalação é **recusada** se forem detetados sinais de anti-cheat. Isto é a única funcionalidade que escreve na pasta de um jogo; o resto do Boostora não toca em ficheiros de jogos.
- **Rollback Transacional (`state_backup.json`):** Antes de qualquer alteração, o estado original do sistema é gravado atomicamente em disco. Tudo é restaurado ao encerrar o jogo, ao clicar em *"Restaurar Sistema ao Padrão"*, ou automaticamente no arranque caso ocorra um crash.
- **Zero-Overhead para IA:** O processo `boostora-ai.exe` é encerrado automaticamente assim que qualquer jogo monitorizado é detetado, libertando 100% da RAM e VRAM.

## Compilar e Executar

```powershell
# Executar todos os testes unitários
cargo test --workspace

# Compilar todo o workspace
cargo build --workspace

# 1. Iniciar o motor de monitorização (Windows Named Pipe: \\.\pipe\BoostoraDaemon)
cargo run -p boostora-daemon

# 2. Iniciar a interface desktop Tauri v2
cargo run -p boostora-ui   # precisa de: cargo build --release -p boostora-daemon (recurso do instalador)

# 3. Executar diagnóstico offline por CLI (opcional)
cargo run -p boostora-ai -- analyze-config profiles/ets2.toml "C:\Users\<user>\Documents\Euro Truck Simulator 2\config.cfg"
```

### Ativar Inferência Local GGUF (Qwen 2.5 1.5B / 3B)

Para compilar o sidecar `boostora-ai` com suporte a modelos GGUF via `llama-cpp-2` (requer CMake + toolchain C++):

```powershell
cargo build -p boostora-ai --features llm --release
```

## Instalador

`npm install && npm run dist` gera o instalador. Usa a ferramenta interna *CodeNext Setup* (defina `BOOSTORA_SETUP_DIR`
ou coloque o repositório CodeNext ao lado); sem ela pode compilar e correr a app normalmente.

## Aviso

Boostora não é afiliado a Valve, Epic, Ubisoft, EA, Microsoft nem a nenhum editor de jogos. Os nomes são dos respetivos donos.
Use por sua conta e risco em jogos online com anti-cheat.

## Licença

MIT — consulte [LICENSE](LICENSE).
