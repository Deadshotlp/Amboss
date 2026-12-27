# Amboss-Einladungscodes (Cloudflare Worker)

Dieser kleine Dienst macht aus einer langen Verbindungsadresse einen Code aus 5 Buchstaben, mit
dem ein Gast einer Live-Sitzung beitritt. **Map-Daten laufen nie darüber**, die gehen direkt und
verschlüsselt zwischen den beiden Rechnern.

## Bereitstellen (einmal, etwa 5 Minuten)

[![Deploy to Cloudflare](https://deploy.workers.cloudflare.com/button)](https://deploy.workers.cloudflare.com/?url=https://github.com/Deadshotlp/Amboss/tree/main/invite-relay)

1. Auf den Knopf klicken und bei Cloudflare anmelden oder ein kostenloses Konto anlegen.
2. GitHub verbinden. Cloudflare legt in deinem GitHub-Konto eine Kopie dieses Ordners als eigenes Repository an.
3. Alle Vorgaben so lassen (Name `amboss-invite`) und bereitstellen.
4. Die Adresse des Workers öffnen, sie sieht so aus: `https://amboss-invite.NAME.workers.dev`.
   Dort muss „Amboss invite relay: OK“ stehen.

**Achtung beim `NAME`:** Er steht später öffentlich im Amboss-Quelltext. Er kann vom Kontonamen
oder der E-Mail-Adresse abgeleitet sein. Ändern lässt er sich im Cloudflare-Dashboard unter
*Workers & Pages* → *Your subdomain* → *Change*, am besten bevor die Adresse in Amboss steht.

Alternative mit Node.js, in diesem Ordner:

```bash
npm install
npx wrangler login
npx wrangler deploy
```

Die Adresse gehört in `DEFAULT_URL` in `src/relay.rs`. Zum Testen reicht die Umgebungsvariable
`AMBOSS_INVITE_RELAY`.

## Was gespeichert wird

* Je Code: Internet- und Heimnetz-Adresse des Gastgebers und des Gasts sowie ein zufälliger
  Schlüssel für genau diese Verbindung. Gelöscht nach 10 Minuten, nach dem Beitritt schon nach einer Minute.
* Je IP-Adresse ein Zähler (30 neue Codes, 10 falsche Versuche in 10 Minuten), danach gelöscht.
* Protokolle sind ausgeschaltet.

Wer den Worker betreibt, könnte Adressen und Schlüssel technisch mitlesen, solange ein Code offen ist.

## Testen

```bash
npx wrangler dev --port 8799
```

Dann im Hauptordner:

```bash
AMBOSS_INVITE_RELAY=http://127.0.0.1:8799 cargo test relay_live -- --ignored
```
