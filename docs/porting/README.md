# Porting UniNote — Windows e Android

Questa cartella contiene il piano operativo e il materiale di coordinamento per il porting desktop Windows (Fase 7) e la predisposizione Android (Fase 8).

| Documento | Contenuto |
|---|---|
| [PLAN.md](PLAN.md) | Goal, team di agenti, ondate, backlog, criteri di accettazione, rischi, protocolli git/wiki |
| [AGENT-BRIEFS.md](AGENT-BRIEFS.md) | Brief pronti da usare per ogni agente (preambolo comune + missione) |
| [STATUS.md](STATUS.md) | Stato corrente di task, branch, PR e blocchi |
| [WINDOWS-SPIKE.md](WINDOWS-SPIKE.md) | Esito dello spike WIN-02: toolchain gvsbuild, assenza di Poppler, Pdfium e impatto ARM64 |
| [WINDOWS-INSTALLER.md](WINDOWS-INSTALLER.md) | Come ottenere e provare l'installer Windows generato dalla CI (artifact, non release) |

## Regole in una riga

- **Nessuna release**: niente tag, `gh release`, store, AUR/Flathub, bump major.
- **Sempre su GitHub**: ogni deliverable committato e pushato su `origin` (branch + PR verso `main`).
- **Wiki locale**: `.uninote-wiki/` resta fuori da Git (RULES §2.3); viene aggiornata e registrata a ogni ondata.
- **Qualità**: `fmt` + `clippy -D warnings` + `test --workspace` verdi prima di ogni merge.
- **Hardware**: i test con penna/tablet sono solo dell'utente, mai dichiarati dagli agenti.
- **Decisioni chiuse**: vedi ADR-044 in `.uninote-wiki/DECISIONS.md` e la tabella in [PLAN.md §0.1](PLAN.md#01-decisioni-approvate-2026-12-03).

## Avvio

L'ordine di esecuzione è definito in [PLAN.md §10](PLAN.md#10-ordine-di-esecuzione-e-avvio). Serve l'approvazione esplicita per l'Ondata 0 (creazione crate `uninote-scene` e `uninote-ffi`, 3 agenti in parallelo).
