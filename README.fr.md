# Deep Search

[English](README.md)

Retrouvez n'importe quel fichier de vos disques en tapant ce dont vous vous souvenez, même approximativement. Pour Windows et Linux : un seul exécutable, sans installation, sans droits administrateur, et rien ne quitte votre ordinateur.

## Utilisation

Téléchargez la [dernière version](https://github.com/SerenityG4K/deep-search/releases/latest), décompressez-la et lancez `deep_search.exe`, ou `./deep_search` sous Linux. La première indexation se fait en arrière-plan et les résultats arrivent au fur et à mesure ; les démarrages suivants sont immédiats, et l'index rattrape aussitôt ce qui a changé entre-temps. Si vous fermez la fenêtre pendant la première lecture, elle se termine en arrière-plan, puis le programme s'arrête. Par défaut, seuls les disques internes sont indexés. Les lecteurs réseau et en ligne, comme Google Drive, s'activent en bas de la fenêtre.

L'interface existe en français et en anglais. Elle suit la langue du système, et se change dans les réglages. La recherche comprend les deux langues à la fois, quel que soit votre choix.

### Exemples

| Vous tapez | Vous obtenez |
| --- | --- |
| `facture edf 2024` | les mots dans n'importe quel ordre, dans le nom ou le chemin |
| `raport`, `fotos`, `kontrat` | la correction des fautes et des mots qui se prononcent pareil |
| `gs` | les initiales : `gui_search.py` |
| `facture` | les synonymes français et anglais : `invoice` |
| `pdf de la semaine dernière` | le type et la période, les vrais PDF d'abord |
| `photos de 2023 de plus de 5 mo` | le type, l'année et la taille |
| `gros fichiers` | plus de 100 Mo, les plus gros d'abord |
| `dernier téléchargement` | le plus récent d'abord |
| `rapport dans documents` | un dossier personnel, même déplacé |

Sous la barre de recherche, des étiquettes montrent ce qui a été compris. Cliquez sur l'une d'elles pour l'annuler.

### Syntaxe précise

| Syntaxe | Effet |
| --- | --- |
| `"compte rendu"` | expression exacte, prise à la lettre |
| `rapport -brouillon` | exclure un mot |
| `facture\|devis` | l'un ou l'autre |
| `rap*2024.pdf` | jokers `*` et `?` |
| `re:^img_\d+` | expression régulière |
| `ext:pdf,docx`, `.pdf` | extensions |
| `type:image` | image, video, audio, document, archive, code, dossier |
| `size:>1go`, `size:1mo..5mo` | taille |
| `date:hier`, `date:2024-03`, `date:7j` | date de modification |
| `dans:compta`, `D:` | dossier ou lecteur |
| `contenu:"mot de passe"` | dans le texte des fichiers |
| `sort:taille` | tri : date, taille, nom, pertinence |

Le bouton **Dans le texte** cherche tous les mots dans le contenu : texte, code, Word, Excel, PowerPoint, OpenDocument, EPUB et PDF. Le bouton **Exact** prend chaque mot à la lettre, sans synonymes ni corrections. Les deux se combinent.

### Voir ce qui occupe vos disques

![La carte des disques](docs/images/fr/map.png)

Le bouton **Voir ce qui occupe vos disques**, ou `Ctrl+D`, dessine une carte de tout ce qui est indexé : plus un rectangle est grand, plus le fichier prend de place, et sa couleur est celle de son extension. Double-cliquez sur un dossier pour y entrer. À côté de la carte, trois listes donnent le contenu du dossier, ses plus gros fichiers et le poids de chaque extension.

Au-dessus, une barre montre comment les extensions se partagent la place, avec le nom et le poids des principales. Un clic sur l'une d'elles la fait ressortir sur la carte ; **Voir ces fichiers** en donne la liste, du plus lourd au plus léger, et `Échap` remontre tout. Une extension garde la même couleur dans tous les dossiers.

- Les tailles sont la **place réellement occupée** : un fichier compressé compte pour ce qu'il prend, un fichier resté en ligne ne compte pas (un bouton permet de les ajouter), et un fichier présent sous plusieurs noms ne compte qu'une fois.
- **Hors de portée** est ce que Windows dit occupé sans que l'application puisse le lire : dossiers protégés, points de restauration, structures du disque.
- Depuis un résultat de recherche, le menu **Voir la place occupée** ouvre la carte au bon endroit.

#### Faire de la place

`Suppr` met l'élément choisi à la Corbeille, comme le lien sous la carte et le menu du clic droit. La carte ne bouge pas : ce que vous supprimez y reste, entouré de rouge, et son nom est barré en rouge dans les listes. `F5` recalcule tout quand vous le voulez.

- Un fichier part tout de suite, puisque la Corbeille permet de le reprendre. Un dossier ou un fichier en ligne demande confirmation, avec ce qu'il contient.
- `Maj+Suppr` supprime définitivement, toujours après confirmation.
- Si la Corbeille ne peut pas garder un élément, trop gros pour elle par exemple, rien n'est supprimé sans votre accord. Windows, lui, l'effacerait sans le dire.
- Les dossiers dont le système ou votre session ont besoin sont refusés.
- La place n'est libérée qu'une fois la Corbeille vidée.

### Raccourcis

| Touche | Action |
| --- | --- |
| `↑` `↓` `Page↑` `Page↓` | parcourir les résultats |
| `Ctrl+Début`, `Ctrl+Fin` | aller au premier, au dernier |
| `Entrée` | ouvrir |
| `Ctrl+Entrée` | afficher dans le dossier |
| `Ctrl+C` | copier le chemin, ou le texte sélectionné |
| `Ctrl+L` | revenir à la recherche |
| `Ctrl+P` | afficher ou masquer le détail |
| `Ctrl+Maj+F` | chercher dans le texte des fichiers |
| `Ctrl+E` | exporter en CSV ou TXT |
| `Ctrl+D` | voir ce qui occupe vos disques |
| `Entrée`, `Retour arrière` | sur la carte : entrer dans un dossier, remonter |
| `F5` | sur la carte : actualiser les tailles |
| `Suppr`, `Maj+Suppr` | sur la carte : mettre à la Corbeille, supprimer définitivement |
| `Ctrl +`, `Ctrl -` | agrandir ou réduire l'interface |
| `F1` | aide complète |
| `Échap` | effacer la recherche, arrêter la lecture |

### En ligne de commande

`dsq` donne les mêmes résultats dans un terminal, partage l'index de l'application et parle la même langue qu'elle :

```bash
dsq "facture 2024" --limit 5
```

```bash
dsq --contenu "mot de passe"
```

```bash
dsq --espace C:\Users --limit 20
```

## Performances mesurées

Sur 4 millions d'éléments, avec un processeur de 16 cœurs et deux SSD NVMe :

| Opération | Durée |
| --- | --- |
| Ouverture de la fenêtre | 0,3 à 0,6 s |
| Relecture de l'index et rattrapage des changements | environ 0,3 s |
| Recherche par nom ou par filtre | 3 à 45 ms |
| Recherche avec correction de fautes | 15 à 30 ms |
| Ouverture de la carte des disques | environ 0,15 s |
| Entrée dans un dossier de la carte | 20 à 30 ms |
| Premier index | 15 à 80 s selon ce que Windows a déjà en mémoire, en arrière-plan |
| Fichier créé ou supprimé pendant l'utilisation | visible en quelques secondes |

## Comment les résultats sont classés

1. **Qualité de la correspondance** : nom exact, début du nom, mot entier, sous-chaîne, pluriel, sigle, synonyme, puis, s'il y a peu de résultats, fautes, prononciation et lettres dans l'ordre.
2. **Emplacement** : vos dossiers personnels passent avant les programmes, le système et les caches.
3. **Fraîcheur et type** : un document récent passe avant un fichier système ancien.
4. **Vos habitudes** : ce que vous ouvrez remonte, surtout pour la recherche qui vous y a mené.

Le panneau de détail indique pourquoi chaque résultat est là. Tout repose sur des règles et un dictionnaire locaux : aucun modèle d'IA et aucune connexion.

## Sécurité et vie privée

- **Vos fichiers restent à vous** : l'application ne modifie aucun fichier, et ne supprime que ce que vous lui demandez de supprimer sur la carte. Pour le reste, elle n'écrit que son index, ses réglages et son journal dans `%LOCALAPPDATA%\DeepSearch` (`~/.local/share/deep-search` sous Linux), et les exports que vous demandez.
- **Jamais administrateur**, et aucune ligne de commande construite à partir d'un nom de fichier.
- **Ouverture confirmée** pour ce qui peut exécuter du code (`.exe`, scripts, macros, raccourcis) ; le bouton par défaut est « Annuler ».
- **Noms trompeurs signalés** : les caractères invisibles qui déguisent une extension (`facture[U+202E]fdp.exe`) sont neutralisés à l'affichage et l'ouverture demande toujours confirmation.
- **Fichiers en ligne jamais téléchargés** : ni aperçu ni lecture du contenu pour un fichier non présent sur le disque.
- **PDF isolés** : ils sont lus dans un processus à part, limité en mémoire et en durée. Un fichier piégé ne peut pas faire tomber l'application.
- **Limites partout** : taille des fichiers lus, bombes ZIP, expressions régulières, longueur des requêtes.
- **Dossiers ignorés** : un dossier que vous écartez dans les réglages sort des résultats aussitôt, et y revient aussitôt si vous changez d'avis.
- **Index protégé** : écriture atomique, somme de contrôle, validation complète à la relecture ; un fichier altéré est ignoré et l'index refait. Un lecteur débranché ne vide jamais l'index : il est relu à son retour.
- **Exports sûrs** : en CSV, les cellules qui ressemblent à une formule sont neutralisées.

Les réglages permettent d'effacer l'historique et l'index à tout moment. L'index contient les noms de vos fichiers, pas leur contenu.

## Limites connues

- **Sous Linux**, les changements ne sont suivis en direct que dans vos dossiers, pas dans ceux du système ; l'index entier est relu à chaque démarrage. Cette version est testée automatiquement, mais n'a pas encore servi au quotidien.
- La recherche dans le contenu lit les fichiers au moment de la requête : elle n'a pas d'index de texte. Sur un disque entier, elle prend du temps, mais les résultats arrivent au fil de l'eau et `Échap` l'arrête.
- Les PDF scannés n'ont pas de texte à extraire, et les anciens formats `.doc`, `.xls` et `.ppt` ne sont pas lus.
- Les changements faits pendant que l'application est fermée sont lus au démarrage dans le journal des disques NTFS. Sur un autre format de disque, comme exFAT, ou si ce journal a été vidé entre-temps, une relecture complète a lieu en arrière-plan ; l'index existant reste utilisable pendant ce temps.
- Une taille ou une date affichée peut dater de quelques instants pour un fichier en cours d'écriture.
- Un index créé avant l'arrivée de la carte donne d'abord des tailles estimées ; la mesure exacte se fait en arrière-plan, une seule fois, le temps d'un premier index.
- Les noms en arabe ou en hébreu s'affichent de gauche à droite.
- Un index de 4 millions d'éléments occupe environ 550 Mo de mémoire vive.

## Développement

Prérequis : Rust 1.95 ou plus récent, avec les Build Tools de Visual Studio sous Windows, ou `gcc` sous Linux.

```bash
cargo test
```

```bash
cargo build --release
```

Les exécutables sont produits dans `target/release/`.

| Dossier | Rôle |
| --- | --- |
| `src/engine/` | moteur, sans dépendance à l'interface |
| `src/ui/` | interface egui |
| `src/platform/` | ce qui dépend du système, seul dossier contenant du code `unsafe` |
| `tests/ui.rs` | parcours réels de l'application, rendus hors écran |
| `tests/pdf.rs` | processus isolé, sur des PDF valides et piégés |
| `examples/verify_index.rs` | compare l'index rattrapé au contenu réel des disques |

Pour faire des essais sans toucher à ses données réelles, `DEEPSEARCH_DATA_DIR` remplace le dossier de données ; il sert aussi à un usage portable.

Pour enregistrer les captures de l'interface pendant les tests :

```bash
DEEPSEARCH_CAPTURE=captures cargo test --test ui
```

## Licences

Code sous licence MIT. Police Atkinson Hyperlegible sous licence OFL, icônes Phosphor sous licence MIT : voir `assets/fonts/`.
