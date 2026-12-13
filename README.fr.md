<div align="center">

# Answer Autopilot

**Moteur de tutorat d'anglais par IA 24/7 véritablement autonome pour WeCom Desktop**

*Traiter la fenêtre WeCom comme un CPU monocœur — ordonnancement coopératif style FreeRTOS × vision Win32 zéro-intrusive en arrière-plan × séparation d'encre rouge avec gros plans × vérification anti-hallucination multimodèle × backend natif pur Rust*

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Backend-Rust%202024-orange.svg)](rust/)
[![Platform](https://img.shields.io/badge/Platform-Windows-0078D6.svg)](#démarrage-rapide)
[![WeCom](https://img.shields.io/badge/Automation-Zero--Intrusive%20Win32-2ea44f.svg)](#1-moteur-visuel-win32-en-arrière-plan-zéro-intrusif)

<p align="center">
  <a href="README.md">简体中文</a> ·
  <a href="README.en.md">English</a> ·
  <a href="README.es.md">Español</a> ·
  <b>Français</b> ·
  <a href="README.ru.md">Русский</a> ·
  <a href="README.ar.md">العربية</a>
</p>

</div>

---

> **Ce n'est pas un simple chatbot démo branché sur une API, mais un système de production autonome en Rust natif pur, éprouvé sur des groupes de tutorat réels à fort volume.**
>
> Il n'injecte aucun hook, ne vole jamais le focus et ne touche pas au presse-papiers. Il lit les photos de copies annotées en rouge et noir, collecte les messages de pseudos purement visuels/emoji, ouvre les historiques transférés, analyse les rédactions `.docx`/`.pdf`, aligne les sujets avec les annales, effectue une relecture sémantique à l'aveugle et un verdict à 3 voix — et intègre **la prise en main mobile sur réseau local**, **l'auto-réparation des services**, **les alertes e-mail anonymisées**, **l'archivage Git** ainsi qu'une **chaîne d'ingénierie AI-Native complète (vérification L1–L4, porte de confidentialité, benchmarks et rollback sûr)**.
>
> Si vous vous intéressez à **l'automatisation Windows non intrusive**, à **la vision multimodale sur copies manuscrites**, à **l'ingénierie LLM anti-hallucination** ou à **Rust natif (Edition 2024)**, offrez une **⭐ Star** au dépôt !

---

## Architecture globale

```mermaid
flowchart LR
    subgraph W["① Couche fenêtre zéro-intrusive (Win32 PrintWindow + PostMessage)"]
        A["Scan toutes les 4s<br/>Interruptions badge rouge"] --> B["Ordonnanceur style FreeRTOS<br/>E/S multi-groupes & vieillissement"]
        B --> C["Mise en page dynamique & curseur<br/>Citations / Retraits / Pseudos visuels / Docs"]
    end

    subgraph V["② Couche vision & preuves (Rust Vision + U2-Flash + Banque FTS5)"]
        C --> D["Originaux HD depuis le cache<br/>Auto-rotation & double colonne"]
        D --> E["Séparation d'encre par hystérésis<br/>Inpainting + gros plans par marque"]
        E --> F["Recherche graduée d'annales<br/>Banque FTS5 → Recherche → Effacement"]
    end

    subgraph M["③ Planification & vérification multimodèle (Ollama + DeepSeek)"]
        F --> G["Ollama local : 9 intentions<br/>JSON Schema strict"]
        G --> H["Routage DeepSeek<br/>Skills du cours ANSWER"]
        H --> I["Boucle anti-hallucination<br/>Options / Genre / Revue aveugle / 3 voix"]
    end

    subgraph O["④ Livraison humanisée, exploitation & ingénierie"]
        I --> J["Envoi segmenté en tourniquet<br/>Humanisation + reprise si complément"]
        J --> K["Tableau de bord Web zéro-dép.<br/>Contrôle mobile / E-mail / Rollback sûr"]
    end
```

---

## 8 points forts qui méritent une Star

### 1. Moteur visuel Win32 en arrière-plan zéro-intrusif
- **Aucune gêne au quotidien** : S'appuie sur `PrintWindow` et `PostMessage` en arrière-plan. **Ne vole jamais le focus, n'accapare ni la souris ni le clavier et ne touche jamais au presse-papiers**, sans injection DLL ni hook protocole.
- **Zéro coordonnée fixe** : Détecte dynamiquement barre de titre, barre latérale, zone de discussion, fond et champ de saisie à chaque image, quelle que soit la taille de fenêtre ou l'échelle DPI multi-écran.
- **Garde-fous stricts** : Vérifie le titre exact du groupe avant tout envoi et consulte le registre d'envoi + l'historique après toute interruption (ni doublon ni paragraphe manquant).

### 2. Ordonnanceur coopératif de fenêtre style FreeRTOS
La fenêtre WeCom se comporte comme un **CPU monocœur**, tandis que l'inférence des LLM tourne en parallèle :
- **Ordonnancement par priorité** : Chaque groupe dispose de tâches `read` (périodique) et `send` (événementielle), plus une tâche globale `context` pour remonter l'historique en cas d'énoncé manquant.
- **Badges non lus comme interruptions matérielles** : Scan silencieux toutes les 4 secondes des badges rouges et aperçus `[N messages]` des groupes muets.
- **Vieillissement anti-famine & isolation des pannes** : Promotion des tâches en attente et backoff isolé par groupe ou ticket.
- **Moteur de flux complet** : Attente de chargement paresseux, protection contre les décalages de date, tolérance OCR, **prise en charge des pseudos uniquement visuels/emoji**, gestion des messages retirés et cités, **ouverture des historiques transférés** et **lecture des pièces jointes `.docx` / `.pdf` / `.txt`**.

### 3. Lire une copie comme un œil humain : séparation d'encre et gros plans
- **Séparation par hystérésis & inpainting** : Extrait l'encre de correction rouge/verte/violette/bleue en filtrant le verso et les bords parasites. Reconstruit une **copie élève propre** et une **copie annotations** numérotée (`R1, R2...`) analysées en parallèle, tout en préservant les marques visibles non encore attribuées.
- **Gros plans par marque & tableaux Cloze inclinés** : Recadre chaque annotation pour distinguer coche, croix ou lettre corrigée, et aligne ligne par ligne les tableaux de réponses Cloze inclinés.
- **Gains mesurés sur données réelles** :

| Évaluation | Approche naïve | Answer Autopilot | Gain |
|---|---|---|---|
| **Correction de copies** (37 trous annotés) | Photo brute au VLM : 21/37 corrects, 5 faux négatifs | Séparation + IDs + gros plans : **32/37 corrects, 0–1 faux négatif** | **56 % → 86 %+** précision |
| **Grammaire avec écriture manuscrite** (72 trous) | OCR seul : 76 % (effacement seul : 64 %) | OCR + effacement + table de contexte U2 + continuité de page | **76 % → 97 %** (70/72) |
| **Cache de prompt** (replanification) | Nouveaux messages en tête (système seul) | Catalogue stable en tête, question en fin ; préchauffage 3 voix | **89 %** de hits cache |

- **Ne jamais rejeter la faute sur l'élève si l'œil humain peut lire** : Avant de demander une nouvelle photo, le système recadre le trou en gros plan pour vérification visuelle.

### 4. Pipeline multimodèle et moteur de Skills pédagogiques
- **Filtre local (Ollama, ex. `qwen3.5:9b`)** : Classe 9 intentions en ~1,5 s avec JSON Schema strict. Ignore les simples remerciements et s'efface dès qu'un enseignant répond manuellement.
- **Routage et explications DeepSeek** : Compréhension écrite, 7-sur-5, cloze, grammaire, rédaction de suite, écrit pratique et écoute reliés aux Skills du cours ([rockpunkgod/ANSWER](https://github.com/rockpunkgod/ANSWER)), avec suivi continu sur 24 heures par élève.
- **Suivis par lots & rattrapage des rédactions oubliées** : Traite des séries multipages complètes et corrige automatiquement une rédaction manuscrite jointe même si l'élève ne l'a pas mentionnée.

### 5. Recherche graduée, banque locale FTS5 et boucle anti-hallucination
- **Preuves sur 4 niveaux** : Banque locale SQLite FTS5 → recherche par image (avec sonde de dégradation silencieuse) → séparation des annotations et lecture des colonnes par OCR local → assemblage multicouche.
- **Vérification fermée** : Contrôle des options sur la photo, vérification du genre rédactionnel, relecture sémantique aveugle avec options mélangées et **verdict majoritaire à 3 voix** (`deepseek-v4-pro`) en cas de divergence avec le corrigé ou l'encre rouge.

### 6. Livraison humanisée et reprise fluide en cours d'envoi
- **Rythme naturel** : Attend la fin des messages de l'élève, accuse réception, puis envoie paragraphe par paragraphe en préservant les sauts de ligne des rédactions modèles et en masquant le résumé interne.
- **Ton naturel (`humanize`)** : Reformule toute mention technique (« OCR », « programme », « effacement ») dans un style professoral naturel.
- **Interruption intelligente** : Si l'élève complète un énoncé manquant pendant l'envoi, la livraison se met en pause entre deux paragraphes, fusionne les nouveaux éléments et poursuit sans répétition.

### 7. Backend natif pur Rust, interface Web zéro-dépendance et contrôle mobile
- **Backend officiel Rust natif pur (Edition 2024)** : `rust/` regroupe plus de 260 fichiers et le moteur `answer-vision` (`rusqlite`, `windows-sys`, `tiny_http`, RapidOCR ONNX). L'ancien backend Python a été entièrement retiré pour une empreinte mémoire réduite et une stabilité maximale.
- **Interface Web zéro-dépendance** : HTML/CSS/JS natif avec schéma de pipeline en 9 étapes temps réel, table des tâches de l'ordonnanceur, suivi des soldes/tokens 24h (avec extension Chrome/Edge) et contrôle manuel par ticket.
- **Prise en main mobile LAN (PWA)** : Appairage Wi-Fi par code à 6 chiffres (cookies HttpOnly hachés + isolation des routes sensibles) pour visualiser WeCom en direct et piloter à distance avec restitution automatique.

### 8. Exploitation autonome et ingénierie AI-Native
- **Supervision, alertes e-mail anonymisées & archivage Git** : Redémarrage automatique en cas de perte de heartbeat (10 min), surveillance d'Ollama et du service de recherche toutes les 30 s, tickets e-mail anonymisés et archivage Git hors-garde.
- **Régression sur 6 domaines, vérification L1–L4 & porte de confidentialité** : Suites d'intégration Rust sans coût API (`rust/tests/regression_*.rs`), `cargo aa verify` avec scan de secrets/confidentialité, tests UI Node, rapport [`TEST_REPORT.md`](TEST_REPORT.md) et GitHub Actions CI.
- **Benchmarks, KPIs en lecture seule & rollback sûr** : Comparaison P50/P95 (`cargo aa bench`), 4 KPIs en lecture seule (`cargo aa metrics`), analyse d'impact (`cargo aa impact`) et mise à jour/rollback automatique (`cargo aa ops`).

---

## Démarrage rapide

### Prérequis
- **OS** : Windows 10 / 11 avec WeCom Desktop connecté
- **Compilation** : Chaîne d'outils stable Rust Edition 2024, x64 MSVC et dépendances OCR natives (voir [Guide de vision native](rust/research/vision.md)) ; Node.js pour les tests de l'interface.
- **Clés** : Clé API DeepSeek (requise) ; U2-Flash, Ollama local (`qwen3.5:9b`) et recherche locale sont optionnels et configurables depuis l'interface Web.

```powershell
git clone https://github.com/rockpunkgod/answer-agent.git
cd answer-agent/rust

$visionDependencyRoot = 'C:/path/to/native-dependencies'
. ./vision/use-windows-deps.ps1 -DependencyRoot $visionDependencyRoot

cargo build --locked --release --features native-ocr
cargo test --locked --release --features native-ocr --lib --bins --tests
```

Vérification graduée sans coût API et répétition de déploiement :

```powershell
cargo aa verify --tier L1
cargo aa verify --tier L2
cargo aa ops rehearsal
```

Lancez `AnswerAutopilot.exe service` puis ouvrez `http://127.0.0.1:8770/`. Consultez [`AGENTS.md`](AGENTS.md), [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) et [`docs/OPERATIONS.md`](docs/OPERATIONS.md).

---

## Licence

Publié sous [Licence MIT](LICENSE). Copyright (c) 2026 **rockpunkgod**.

---

<div align="center">

**Cette architecture autonome, la séparation d'encre par vision ou l'ingénierie Rust native pure vous inspirent ?**

**Laissez une ⭐ Star pour soutenir le projet — Issues et PRs sont les bienvenus !**

</div>
