# Changelog

## [3.2.0](https://github.com/DemianosHB/neodysk/compare/v3.1.0...v3.2.0) (2027-01-02)


### Features

* **addon:** limit streams, bandwidth and data per access link ([#1410](https://github.com/DemianosHB/neodysk/issues/1410)) (@DemianosHB) ([3f226f4](https://github.com/DemianosHB/neodysk/commit/3f226f46f43b791680e04471dc4f8884c48be85b))
* **addon:** state what library files contain in the stream list ([#1401](https://github.com/DemianosHB/neodysk/issues/1401)) (@DemianosHB) ([6c0a199](https://github.com/DemianosHB/neodysk/commit/6c0a199c8c682ab798e67d5fd0e2558de1d91ebe))
* **addon:** templates for the name and description of a stream ([#1413](https://github.com/DemianosHB/neodysk/issues/1413)) (@DemianosHB) ([cc56e42](https://github.com/DemianosHB/neodysk/commit/cc56e42680c269cb5f2cf7fbdfecc877023faa0f))
* **addon:** title catalog with posters inside the player ([#1402](https://github.com/DemianosHB/neodysk/issues/1402)) (@DemianosHB) ([894e1d7](https://github.com/DemianosHB/neodysk/commit/894e1d7340d32931471eab66dfaa29fdc35eeb9f))
* **api:** export waiting reads to Prometheus ([#1293](https://github.com/DemianosHB/neodysk/issues/1293)) (@DemianosHB) ([dec9bc6](https://github.com/DemianosHB/neodysk/commit/dec9bc694553ba76e510a40e5222a54bc94c1eef)), refs [#2415](https://github.com/DemianosHB/neodysk/issues/2415)
* **api:** the next episode starts in the same quality ([#1388](https://github.com/DemianosHB/neodysk/issues/1388)) (@DemianosHB) ([9ef7f65](https://github.com/DemianosHB/neodysk/commit/9ef7f6557381d30b2b72157290efdd8371e45db5))
* **api:** the same release from several indexers is listed once, with automatic fallback between them ([#1389](https://github.com/DemianosHB/neodysk/issues/1389)) (@DemianosHB) ([ebbe475](https://github.com/DemianosHB/neodysk/commit/ebbe475ba52a102aa0d3f4ff852c0215657ea6fe))
* job progress, HolyArrs libraries and safer library cleanup from upstream ([#1366](https://github.com/DemianosHB/neodysk/issues/1366)) (@DemianosHB) ([8797295](https://github.com/DemianosHB/neodysk/commit/879729572a9b65fdd2e8cc1034c099bc51012b5c))
* **notifications:** remind before an indexer or provider subscription ends ([#1391](https://github.com/DemianosHB/neodysk/issues/1391)) (@DemianosHB) ([4a29b07](https://github.com/DemianosHB/neodysk/commit/4a29b072429b3d3db182d21c172b4e3b657a8164))
* **notifications:** say when an indexer stops working, and when it is back ([#1390](https://github.com/DemianosHB/neodysk/issues/1390)) (@DemianosHB) ([0c2d689](https://github.com/DemianosHB/neodysk/commit/0c2d689c7e59517d49640322d924af14b96ae4ff))
* reset a forgotten password, allow file manager deletes from Settings and port upstream fixes ([#1334](https://github.com/DemianosHB/neodysk/issues/1334)) (@DemianosHB) ([613924f](https://github.com/DemianosHB/neodysk/commit/613924feb4b6e26541197355a464afdccc94582c))
* **scrobble:** report playback of access links to Trakt ([#1403](https://github.com/DemianosHB/neodysk/issues/1403)) (@DemianosHB) ([85a1bec](https://github.com/DemianosHB/neodysk/commit/85a1bec7f472d9f506612b45a5663e270ed24402))
* **scrobble:** report playback to Simkl and MDBList too ([#1404](https://github.com/DemianosHB/neodysk/issues/1404)) (@DemianosHB) ([adb5110](https://github.com/DemianosHB/neodysk/commit/adb51108fff9c5bcbfe573c7246add22190d4f6f))
* **search:** also search under a title's other names ([#1399](https://github.com/DemianosHB/neodysk/issues/1399)) (@DemianosHB) ([55e28a8](https://github.com/DemianosHB/neodysk/commit/55e28a882e7223565f06376b702edb7b61d102d7))
* **search:** export and import a search profile's release rules ([#1412](https://github.com/DemianosHB/neodysk/issues/1412)) (@DemianosHB) ([7361bfe](https://github.com/DemianosHB/neodysk/commit/7361bfe397ca4b268accf2462bd08f0877fb4354))
* **search:** fill short episode results with season packs ([#1397](https://github.com/DemianosHB/neodysk/issues/1397)) (@DemianosHB) ([dbee368](https://github.com/DemianosHB/neodysk/commit/dbee368e21e657cf40416bd856cf292492501828))
* **search:** find anime by absolute number and daily shows by air date ([#1398](https://github.com/DemianosHB/neodysk/issues/1398)) (@DemianosHB) ([d488379](https://github.com/DemianosHB/neodysk/commit/d488379e0759797c6b99e2f7f04c220c4cc31451))
* **search:** score releases by name patterns in search profiles ([#1411](https://github.com/DemianosHB/neodysk/issues/1411)) (@DemianosHB) ([47275d2](https://github.com/DemianosHB/neodysk/commit/47275d28d570e9c66a6ce4b9f9b21506f1801731))
* smarter settings search, steadier pages and upstream fixes ([#1344](https://github.com/DemianosHB/neodysk/issues/1344)) (@DemianosHB) ([7986c4e](https://github.com/DemianosHB/neodysk/commit/7986c4ee34a1d060eec16f23952abcb0eebfcb44))
* **stream:** keep the start and end of library files on disk ([#1414](https://github.com/DemianosHB/neodysk/issues/1414)) (@DemianosHB) ([56a1053](https://github.com/DemianosHB/neodysk/commit/56a10538ca8b3bebc7dfa20c97e983238f27d900))
* **ui:** separate Arr and streaming client keys in Download client settings ([#1295](https://github.com/DemianosHB/neodysk/issues/1295)) (@DemianosHB) ([ea071b9](https://github.com/DemianosHB/neodysk/commit/ea071b9885b1b9c9a6a4ad395ba250a03a2f1c19)), refs [#2423](https://github.com/DemianosHB/neodysk/issues/2423)
* **watchlists:** read Simkl and AniList watchlists ([#1405](https://github.com/DemianosHB/neodysk/issues/1405)) (@DemianosHB) ([3a8a6a9](https://github.com/DemianosHB/neodysk/commit/3a8a6a9fcdba5ea38ad46c6ef7f8b2b870a67d3d))


### Bug Fixes

* **db:** fail a SQLite backup when the repair store cannot open (@DemianosHB) ([6acfa0b](https://github.com/DemianosHB/neodysk/commit/6acfa0b3eb32b0a300a455468f908a4b180e6f05)), refs [#2421](https://github.com/DemianosHB/neodysk/issues/2421)
* **db:** preserve the last backup when the repair store cannot open ([#1292](https://github.com/DemianosHB/neodysk/issues/1292)) (@DemianosHB) ([6acfa0b](https://github.com/DemianosHB/neodysk/commit/6acfa0b3eb32b0a300a455468f908a4b180e6f05))
* **db:** start reliably after an upgrade with a large SQLite library ([#1408](https://github.com/DemianosHB/neodysk/issues/1408)) (@DemianosHB) ([bb0c7e5](https://github.com/DemianosHB/neodysk/commit/bb0c7e5d44bf803fb69c64353cce16e9611da590))
* **deps:** bump glob in the UI ([#1348](https://github.com/DemianosHB/neodysk/issues/1348)) (@DemianosHB) ([3e82981](https://github.com/DemianosHB/neodysk/commit/3e829815aeb37ffb230f5b740a70325676c0e1ee)), refs [#2478](https://github.com/DemianosHB/neodysk/issues/2478)
* **deps:** Bump the npm-minor-and-patch group in /rust/ui with 3 updates ([#1393](https://github.com/DemianosHB/neodysk/issues/1393)) ([@dependabot](https://github.com/dependabot)[bot]) ([b284806](https://github.com/DemianosHB/neodysk/commit/b284806b6a9ff57831122a69f049d7e494c0901a))
* **import:** fail on missing content and accept repeated RAR volumes ([#1370](https://github.com/DemianosHB/neodysk/issues/1370)) (@DemianosHB) ([ba0b7ea](https://github.com/DemianosHB/neodysk/commit/ba0b7ead2c7af965bd340eb7a347c37b95ecc9b5))
* **import:** keep handed off files when a commit is not confirmed ([#1294](https://github.com/DemianosHB/neodysk/issues/1294)) (@DemianosHB) ([99e6f94](https://github.com/DemianosHB/neodysk/commit/99e6f94046dd4f2a56c11fcb4d5293e39dc4de62)), refs [#2426](https://github.com/DemianosHB/neodysk/issues/2426)
* **import:** recover leading reposts and check duplicate part numbers ([#1333](https://github.com/DemianosHB/neodysk/issues/1333)) (@DemianosHB) ([e7d40d4](https://github.com/DemianosHB/neodysk/commit/e7d40d49ce9735caf8cfebe2bb8dd9d2c89a86a7)), refs [#2438](https://github.com/DemianosHB/neodysk/issues/2438)
* list each version once in the release notes and publish only images that start ([#1372](https://github.com/DemianosHB/neodysk/issues/1372)) (@DemianosHB) ([7ff0f1e](https://github.com/DemianosHB/neodysk/commit/7ff0f1ec53fabd0df8175616c3a38466b7c0a363))
* **mount:** distinguish system containers from image containers (@DemianosHB) ([7662b5c](https://github.com/DemianosHB/neodysk/commit/7662b5cce3fa5356bfc9f363f41d835fecbb8449)), refs [#2446](https://github.com/DemianosHB/neodysk/issues/2446)
* **mount:** distinguish system containers from image runtimes ([#1332](https://github.com/DemianosHB/neodysk/issues/1332)) (@DemianosHB) ([7662b5c](https://github.com/DemianosHB/neodysk/commit/7662b5cce3fa5356bfc9f363f41d835fecbb8449))
* **mount:** preserve lookup timeouts and secure direct mounts ([#1317](https://github.com/DemianosHB/neodysk/issues/1317)) (@DemianosHB) ([d7a452c](https://github.com/DemianosHB/neodysk/commit/d7a452c3f7c0f5261c460f485487d89da9604dbd))
* **mount:** prevent peer recovery from interrupting mount cleanup ([#1320](https://github.com/DemianosHB/neodysk/issues/1320)) (@DemianosHB) ([dae2991](https://github.com/DemianosHB/neodysk/commit/dae299187213054fc1c1b6d49666f66227a0ce8a))
* **nntp:** prevent TLS certificate errors for Supernews users ([#1290](https://github.com/DemianosHB/neodysk/issues/1290)) (@DemianosHB) ([e0e20c4](https://github.com/DemianosHB/neodysk/commit/e0e20c48adf0723a0823ff57d31cea714aab182f)), refs [#2411](https://github.com/DemianosHB/neodysk/issues/2411)
* **playback:** damaged MKV and WebM files keep playing in strict players ([#1392](https://github.com/DemianosHB/neodysk/issues/1392)) (@DemianosHB) ([9badff3](https://github.com/DemianosHB/neodysk/commit/9badff30dd96daee098abae26caa4b1a27f39f16))
* **sab:** identify shared NZB downloads as SABnzbd 5.2.0 ([#1291](https://github.com/DemianosHB/neodysk/issues/1291)) (@DemianosHB) ([135c669](https://github.com/DemianosHB/neodysk/commit/135c669e1016d07c86d14f48ce7151839c4ab1bc))
* **sab:** send SABnzbd/5.2.0 for shared NZB downloads (@DemianosHB) ([135c669](https://github.com/DemianosHB/neodysk/commit/135c669e1016d07c86d14f48ce7151839c4ab1bc)), refs [#2413](https://github.com/DemianosHB/neodysk/issues/2413)
* **search:** never play another episode than the one clicked ([#1396](https://github.com/DemianosHB/neodysk/issues/1396)) (@DemianosHB) ([7f3b082](https://github.com/DemianosHB/neodysk/commit/7f3b082c6979ffd74a39089c3a55f8f3f840776f))
* **stream:** keep later viewers from losing read-ahead during playback ([#1321](https://github.com/DemianosHB/neodysk/issues/1321)) (@DemianosHB) ([9d37ee9](https://github.com/DemianosHB/neodysk/commit/9d37ee9cd9fd4f19a8540ed38aed7908ad2d0870))
* **ui:** preserve page state through connection outages ([#1349](https://github.com/DemianosHB/neodysk/issues/1349)) (@DemianosHB) ([2a6fa76](https://github.com/DemianosHB/neodysk/commit/2a6fa768af385705c72ea23b69db67c6a7d21a07))
* **ui:** preserve stored keys and clarify settings ([#1303](https://github.com/DemianosHB/neodysk/issues/1303)) (@DemianosHB) ([77178e6](https://github.com/DemianosHB/neodysk/commit/77178e6912801355011170456a8dc6dddf0dbc88)), refs [#2429](https://github.com/DemianosHB/neodysk/issues/2429)


### Performance Improvements

* **mount:** advertise a 1 MiB max_write (@DemianosHB) ([0e25158](https://github.com/DemianosHB/neodysk/commit/0e25158097e46215767345a3faff726d1d281568))
* **mount:** allow larger kernel page-cache reads ([#1308](https://github.com/DemianosHB/neodysk/issues/1308)) (@DemianosHB) ([0e25158](https://github.com/DemianosHB/neodysk/commit/0e25158097e46215767345a3faff726d1d281568))
* **mount:** raise the Balanced FUSE background limit to 256 ([#1281](https://github.com/DemianosHB/neodysk/issues/1281)) (@DemianosHB) ([24e79ca](https://github.com/DemianosHB/neodysk/commit/24e79ca2f0999be3e1683e9ffec2707383848ce7))
* **mount:** report a smaller read size for directories (@DemianosHB) ([c153b8e](https://github.com/DemianosHB/neodysk/commit/c153b8e874e8cc78377a6a44cb6bdb334e0e7993)), refs [#2437](https://github.com/DemianosHB/neodysk/issues/2437)
* **mount:** report smaller IO blocks for folders (@DemianosHB) ([968e239](https://github.com/DemianosHB/neodysk/commit/968e239f6ca3061a7839a72f5e8134d58808defc))
* **mount:** use smaller directory buffers for folder scans ([#1309](https://github.com/DemianosHB/neodysk/issues/1309)) (@DemianosHB) ([968e239](https://github.com/DemianosHB/neodysk/commit/968e239f6ca3061a7839a72f5e8134d58808defc))
* **mount:** use smaller directory read buffers for folder scans ([#1322](https://github.com/DemianosHB/neodysk/issues/1322)) (@DemianosHB) ([c153b8e](https://github.com/DemianosHB/neodysk/commit/c153b8e874e8cc78377a6a44cb6bdb334e0e7993))
* **nntp:** jumping in a playing file starts sooner when connections are busy ([#1272](https://github.com/DemianosHB/neodysk/issues/1272)) (@DemianosHB) ([12a90e2](https://github.com/DemianosHB/neodysk/commit/12a90e28214af52e1a55ffb85c6868917e91a152)), refs [#2409](https://github.com/DemianosHB/neodysk/issues/2409)
* **stream:** download less when players drop ranges early ([#1311](https://github.com/DemianosHB/neodysk/issues/1311)) (@DemianosHB) ([453c1e8](https://github.com/DemianosHB/neodysk/commit/453c1e803a34abcaab9eca8e7cf4bbf19faae203))
* **stream:** grow read-ahead for sustained large direct reads ([#1301](https://github.com/DemianosHB/neodysk/issues/1301)) (@DemianosHB) ([2833e0f](https://github.com/DemianosHB/neodysk/commit/2833e0ffbcfbf2a88dd028e4f673b5edf3039574))
* **stream:** keep read-ahead when playback steps back ([#1310](https://github.com/DemianosHB/neodysk/issues/1310)) (@DemianosHB) ([64f1ef7](https://github.com/DemianosHB/neodysk/commit/64f1ef7d49c8626fb7ceb81b3b3e72167d7d39b9))

## [3.1.0](https://github.com/DemianosHB/neodysk/compare/v3.0.0...v3.1.0) (2026-12-25)


### Features

* **arr:** add neodysk to an Arr as its download client, from the Arr and the wizard ([#1173](https://github.com/DemianosHB/neodysk/issues/1173)) ([5cbb794](https://github.com/DemianosHB/neodysk/commit/5cbb794a2e68f99bc11dbb525b1d5136c81c8d83))
* **health:** let a category have its own health rules ([#1266](https://github.com/DemianosHB/neodysk/issues/1266)) ([687a05d](https://github.com/DemianosHB/neodysk/commit/687a05d4c4c9136ea429babfd34b7045d50c794e))
* **health:** turn on PAR2 repair in Settings → Health monitoring ([#1248](https://github.com/DemianosHB/neodysk/issues/1248)) ([cae5c78](https://github.com/DemianosHB/neodysk/commit/cae5c7863dc1155f04ad172c6802f4fc83308059))
* **notifications:** name the import, file and provider a notification is about ([544e6e9](https://github.com/DemianosHB/neodysk/commit/544e6e9b0f93909563334cf4a6f160d70c8636ab)), closes [#2326](https://github.com/DemianosHB/neodysk/issues/2326)
* **notifications:** name the import, file and provider in notifications ([#1197](https://github.com/DemianosHB/neodysk/issues/1197)) ([544e6e9](https://github.com/DemianosHB/neodysk/commit/544e6e9b0f93909563334cf4a6f160d70c8636ab))
* **par2:** estimate remaining source work for the current repair set ([#1191](https://github.com/DemianosHB/neodysk/issues/1191)) ([ab27e0d](https://github.com/DemianosHB/neodysk/commit/ab27e0d3ddb2b93f10d14303c389d403d6ca30f3)), closes [#2346](https://github.com/DemianosHB/neodysk/issues/2346)
* **par2:** report measured counts for the active repair phase ([#1190](https://github.com/DemianosHB/neodysk/issues/1190)) ([6211153](https://github.com/DemianosHB/neodysk/commit/6211153c1d30ece31f1510940ce53240ea82df48))
* **providers:** share one connection limit per account ([af065b4](https://github.com/DemianosHB/neodysk/commit/af065b430938e9ebef498824edcae03fd4534a5d))
* **providers:** stay within the connection limit of each provider account ([#1129](https://github.com/DemianosHB/neodysk/issues/1129)) ([af065b4](https://github.com/DemianosHB/neodysk/commit/af065b430938e9ebef498824edcae03fd4534a5d))
* **queue:** act on several entries at once and take dropped NZBs ([#1175](https://github.com/DemianosHB/neodysk/issues/1175)) ([0892730](https://github.com/DemianosHB/neodysk/commit/0892730421608e95125b710981ca275e8457a5f4))
* **queue:** verify decoded article offsets on opt-in imports ([#1123](https://github.com/DemianosHB/neodysk/issues/1123)) ([16be30b](https://github.com/DemianosHB/neodysk/commit/16be30b064b29d56e63277de50eaa060334f2b18)), closes [#1103](https://github.com/DemianosHB/neodysk/issues/1103)
* **search:** add Easynews accounts as a search source (experimental) ([#1270](https://github.com/DemianosHB/neodysk/issues/1270)) ([748c3c4](https://github.com/DemianosHB/neodysk/commit/748c3c4b11e5dab7e33f9b43bf57abf6ad24ed7f))
* **search:** find movies and series by title ([#1199](https://github.com/DemianosHB/neodysk/issues/1199)) ([d8cc657](https://github.com/DemianosHB/neodysk/commit/d8cc6578d78a971309a238c24cc12870259ee15f))
* **search:** order stream lists with shared availability data from AvailNZB ([#1268](https://github.com/DemianosHB/neodysk/issues/1268)) ([0d10072](https://github.com/DemianosHB/neodysk/commit/0d10072404b936c9ccfbe84b55a38f08947568de))
* **search:** sort, filter and pick a profile, and say what is already queued ([#1176](https://github.com/DemianosHB/neodysk/issues/1176)) ([75da759](https://github.com/DemianosHB/neodysk/commit/75da759cda3616868092fe95a9daab899016e6eb))
* **stream:** continue a failing library file from a release of the same size ([#1267](https://github.com/DemianosHB/neodysk/issues/1267)) ([b451f0b](https://github.com/DemianosHB/neodysk/commit/b451f0b93905a1ddd14e6ff3a1446889755b9a00))
* **stream:** prepare the next episode while one plays ([#1265](https://github.com/DemianosHB/neodysk/issues/1265)) ([0a0cb3f](https://github.com/DemianosHB/neodysk/commit/0a0cb3fe56de3bf17c4b3c2d7b2054d5aea85a17))
* **ui:** add a getting-started list and show unreachable providers on Overview ([#1171](https://github.com/DemianosHB/neodysk/issues/1171)) ([da44bf8](https://github.com/DemianosHB/neodysk/commit/da44bf8c4a1c252d5d1a624a9e6116d69ad6c879))
* **ui:** choose what a search profile requires, prefers and leaves out ([#1264](https://github.com/DemianosHB/neodysk/issues/1264)) ([66d9f36](https://github.com/DemianosHB/neodysk/commit/66d9f36b1e3d4a065e4c6a7f2cac61cb679892d0))
* **ui:** edit indexers, feeds and watchlists and test an indexer before saving ([#1165](https://github.com/DemianosHB/neodysk/issues/1165)) ([6f6a420](https://github.com/DemianosHB/neodysk/commit/6f6a4205917318d4afa8b137b106e20d8359c0c4))
* **ui:** edit indexers, feeds and watchlists in place and test an indexer before saving ([6f6a420](https://github.com/DemianosHB/neodysk/commit/6f6a4205917318d4afa8b137b106e20d8359c0c4)), closes [#1133](https://github.com/DemianosHB/neodysk/issues/1133)
* **ui:** make the setup wizard forgiving, with tested logins and clear errors ([#1167](https://github.com/DemianosHB/neodysk/issues/1167)) ([799b450](https://github.com/DemianosHB/neodysk/commit/799b4500a4753bcc9fe5db077c86b8549550f73e))
* **ui:** make the setup wizard forgiving: Enter, Back, tested logins, clear errors ([799b450](https://github.com/DemianosHB/neodysk/commit/799b4500a4753bcc9fe5db077c86b8549550f73e)), closes [#1135](https://github.com/DemianosHB/neodysk/issues/1135)
* **ui:** make the Watchtower pages and settings understandable ([#1166](https://github.com/DemianosHB/neodysk/issues/1166)) ([54d66e3](https://github.com/DemianosHB/neodysk/commit/54d66e3b60bb99c169371e0776125319081871b9))
* **ui:** search single settings and keep expert settings behind Advanced ([#1198](https://github.com/DemianosHB/neodysk/issues/1198)) ([c456e71](https://github.com/DemianosHB/neodysk/commit/c456e716c5a829c0545bd0509526723dcc9141aa))
* **ui:** shorter Sessions list, and Direct plays paged and limited to 7 days ([#1174](https://github.com/DemianosHB/neodysk/issues/1174)) ([5a0c064](https://github.com/DemianosHB/neodysk/commit/5a0c0646d42878484ba510711c12db66c486b36d))
* **ui:** the overview shows direct plays per indexer and counts every NZB download ([#1269](https://github.com/DemianosHB/neodysk/issues/1269)) ([01f492e](https://github.com/DemianosHB/neodysk/commit/01f492ef224d8c8faac35b831ee19a904d223ca1))


### Bug Fixes

* **auth:** wrong passwords from other addresses no longer lock you out ([#1255](https://github.com/DemianosHB/neodysk/issues/1255)) ([fa57e05](https://github.com/DemianosHB/neodysk/commit/fa57e05033c81164cbee71a2fa4d8a980e06201b))
* check a repaired file in full before importing it, and stop retrying when the repair is lost ([#1246](https://github.com/DemianosHB/neodysk/issues/1246)) ([c5cd2df](https://github.com/DemianosHB/neodysk/commit/c5cd2dfa37e1f934ec9cdd0701b372e7ffb433fa))
* check files with a repaired listed article before a retry publishes them ([78465d4](https://github.com/DemianosHB/neodysk/commit/78465d4c2c1b3f799663c5c4059d11be18602ded)), closes [#1250](https://github.com/DemianosHB/neodysk/issues/1250) [#2402](https://github.com/DemianosHB/neodysk/issues/2402)
* check PAR2-repaired files before a retried import publishes them ([#1253](https://github.com/DemianosHB/neodysk/issues/1253)) ([78465d4](https://github.com/DemianosHB/neodysk/commit/78465d4c2c1b3f799663c5c4059d11be18602ded))
* **ci:** match Rust-line tags by major version &gt;= 2 instead of v2* ([#1116](https://github.com/DemianosHB/neodysk/issues/1116)) ([9d7a95b](https://github.com/DemianosHB/neodysk/commit/9d7a95b43248672b1f1ea818a1006e33c8d9e462))
* **db:** direct restore space warnings to the database disk ([#1184](https://github.com/DemianosHB/neodysk/issues/1184)) ([3cc3f7e](https://github.com/DemianosHB/neodysk/commit/3cc3f7e5738bde1483085ab49a754c2aef5b137e)), closes [#2328](https://github.com/DemianosHB/neodysk/issues/2328)
* **db:** retain verified PAR2 bucket keys after the last reference is removed ([#1193](https://github.com/DemianosHB/neodysk/issues/1193)) ([d165c7b](https://github.com/DemianosHB/neodysk/commit/d165c7bc794470b65628c44338e6cacbf7f41950)), closes [#2330](https://github.com/DemianosHB/neodysk/issues/2330)
* **deps:** bump lzma-rust2, tokio and quick-xml ([#1212](https://github.com/DemianosHB/neodysk/issues/1212)) ([215133e](https://github.com/DemianosHB/neodysk/commit/215133e10cace5a77fe098e8b2f30b23cd3a9a44)), closes [#2368](https://github.com/DemianosHB/neodysk/issues/2368) [#2366](https://github.com/DemianosHB/neodysk/issues/2366) [#2367](https://github.com/DemianosHB/neodysk/issues/2367)
* **deps:** Bump postcss-selector-parser from 7.1.6 to 7.2.1 in /rust/ui ([#1196](https://github.com/DemianosHB/neodysk/issues/1196)) ([fb69c56](https://github.com/DemianosHB/neodysk/commit/fb69c564af4e6b133f30f9052e4a38bc98a7ed76))
* **deps:** bump the npm minor and patch group in the UI ([#1195](https://github.com/DemianosHB/neodysk/issues/1195)) ([58ae370](https://github.com/DemianosHB/neodysk/commit/58ae3705f09d45b73424f779c408caa2e8ca18e6)), closes [#2357](https://github.com/DemianosHB/neodysk/issues/2357)
* **deps:** raise the website's domutils to 4.1 ([#1251](https://github.com/DemianosHB/neodysk/issues/1251)) ([d4be3ce](https://github.com/DemianosHB/neodysk/commit/d4be3cebe7e87257337825f4be61174f1924d9fd))
* **health:** keep files that had a PAR2 repair and stop repairs repeating downloads ([9a81f1e](https://github.com/DemianosHB/neodysk/commit/9a81f1e0af344f6845449e4981023aa4d26d35cd)), closes [#2383](https://github.com/DemianosHB/neodysk/issues/2383)
* **health:** PAR2 repair no longer risks deleting repaired files or downloading a release again and again ([#1243](https://github.com/DemianosHB/neodysk/issues/1243)) ([9a81f1e](https://github.com/DemianosHB/neodysk/commit/9a81f1e0af344f6845449e4981023aa4d26d35cd))
* import posts with incomplete headers and complete the SABnzbd queue fields ([#1222](https://github.com/DemianosHB/neodysk/issues/1222)) ([cc82181](https://github.com/DemianosHB/neodysk/commit/cc82181ba5f15c26fc3843892555073f520d6cfd))
* **import:** keep the names of packs tagged 1x02 or S01 - E02 ([a2b6923](https://github.com/DemianosHB/neodysk/commit/a2b69237d1f9bdae5b6fc48ba10672f1e97b79b4)), closes [#2373](https://github.com/DemianosHB/neodysk/issues/2373)
* **import:** season packs named only 1x02 or S01 - E02 keep their episode numbers ([#1227](https://github.com/DemianosHB/neodysk/issues/1227)) ([a2b6923](https://github.com/DemianosHB/neodysk/commit/a2b69237d1f9bdae5b6fc48ba10672f1e97b79b4))
* **import:** stop multi-volume RAR imports from joining parts of different files ([#1211](https://github.com/DemianosHB/neodysk/issues/1211)) ([b14f861](https://github.com/DemianosHB/neodysk/commit/b14f861a33a4309d6b22038b5244ab26dd196e6b)), closes [#2363](https://github.com/DemianosHB/neodysk/issues/2363)
* **mount:** playback no longer fails at the moment a PAR2 repair is saved ([6272a95](https://github.com/DemianosHB/neodysk/commit/6272a95ff29511f29e3f0f8faeb39d9519306b75)), closes [#2390](https://github.com/DemianosHB/neodysk/issues/2390)
* **nntp:** parse 64-bit yEnc CRCs and check single-part pcrc32 ([#1207](https://github.com/DemianosHB/neodysk/issues/1207)) ([88dc154](https://github.com/DemianosHB/neodysk/commit/88dc154c317125830f4637ebe8e591f7c3f3e432)), closes [#2358](https://github.com/DemianosHB/neodysk/issues/2358)
* **nntp:** place multipart articles that omit =ypart by part number ([#1208](https://github.com/DemianosHB/neodysk/issues/1208)) ([52e4524](https://github.com/DemianosHB/neodysk/commit/52e452406545b9c93a10698a48e2dd7a6cc77417))
* **nntp:** speed tests and auto-tune no longer fail on their own extra connections ([#1127](https://github.com/DemianosHB/neodysk/issues/1127)) ([5af5c12](https://github.com/DemianosHB/neodysk/commit/5af5c12638553407ac8788f8dcabf3754b3c2882))
* **par2:** distinguish repair requests from decoded provider bytes ([#1189](https://github.com/DemianosHB/neodysk/issues/1189)) ([60a0c2c](https://github.com/DemianosHB/neodysk/commit/60a0c2c4946f104608c24376b98c34811bc2960c)), closes [#2340](https://github.com/DemianosHB/neodysk/issues/2340)
* **par2:** explain the 4 GB repair limit and check for unused files sooner ([#1185](https://github.com/DemianosHB/neodysk/issues/1185)) ([7487a22](https://github.com/DemianosHB/neodysk/commit/7487a227ab2b83c62237f58e52342af2b836c831)), closes [#2331](https://github.com/DemianosHB/neodysk/issues/2331)
* **par2:** keep existing repairs when local storage fills up ([#1178](https://github.com/DemianosHB/neodysk/issues/1178)) ([0a64f36](https://github.com/DemianosHB/neodysk/commit/0a64f3669a7a4f208f9b47876eab18dd6a2543dd)), closes [#2327](https://github.com/DemianosHB/neodysk/issues/2327)
* **par2:** keep retry reasons visible while repairs and checks run ([#1186](https://github.com/DemianosHB/neodysk/issues/1186)) ([1e2259f](https://github.com/DemianosHB/neodysk/commit/1e2259ffc4c31caaf84b9a6f0baa0634bd8e8af4)), closes [#2334](https://github.com/DemianosHB/neodysk/issues/2334)
* **par2:** repair missing parts hidden by duplicate NZB entries ([#1120](https://github.com/DemianosHB/neodysk/issues/1120)) ([51605f8](https://github.com/DemianosHB/neodysk/commit/51605f8240b42780050a7cc4dc472be9df49112a)), closes [#1095](https://github.com/DemianosHB/neodysk/issues/1095)
* **par2:** report a later article miss as typed loss ([#1182](https://github.com/DemianosHB/neodysk/issues/1182)) ([0495248](https://github.com/DemianosHB/neodysk/commit/04952489f44c41cbd16cdec1d29388ef78b3dcc1))
* **par2:** settle interrupted claims before starting queue and health ([#1181](https://github.com/DemianosHB/neodysk/issues/1181)) ([8a251df](https://github.com/DemianosHB/neodysk/commit/8a251df890b68ac3e2a18737948035c2eea31faa))
* **par2:** settle repair claims in the publication transaction ([#1179](https://github.com/DemianosHB/neodysk/issues/1179)) ([b3fcc5d](https://github.com/DemianosHB/neodysk/commit/b3fcc5dfc75faee7a702b7d0de183894d651444f)), closes [#2338](https://github.com/DemianosHB/neodysk/issues/2338)
* **par2:** show which repair step is running and where it stopped ([#1188](https://github.com/DemianosHB/neodysk/issues/1188)) ([c6a1a2a](https://github.com/DemianosHB/neodysk/commit/c6a1a2aee10a1cf7d3b510e8aaf1b552bcde89a5)), closes [#2335](https://github.com/DemianosHB/neodysk/issues/2335)
* playback no longer fails at the moment a PAR2 repair is saved ([#1247](https://github.com/DemianosHB/neodysk/issues/1247)) ([6272a95](https://github.com/DemianosHB/neodysk/commit/6272a95ff29511f29e3f0f8faeb39d9519306b75))
* **play:** queue a play job together with its content group ([#1177](https://github.com/DemianosHB/neodysk/issues/1177)) ([37057a4](https://github.com/DemianosHB/neodysk/commit/37057a4707f87e3914968c3087ddb761bb0fb797))
* **queue:** compare decoded surplus copies after provider fallback ([#1183](https://github.com/DemianosHB/neodysk/issues/1183)) ([eaae82b](https://github.com/DemianosHB/neodysk/commit/eaae82b5d9b56f49a2135b402ed4d6adcd062029)), closes [#2332](https://github.com/DemianosHB/neodysk/issues/2332)
* **queue:** import files when PAR2 restores a missing first article ([#1122](https://github.com/DemianosHB/neodysk/issues/1122)) ([3661b0a](https://github.com/DemianosHB/neodysk/commit/3661b0a815a1f6aef23c40a8c6612718d021ece2)), closes [#1100](https://github.com/DemianosHB/neodysk/issues/1100)
* **queue:** let PAR2 recover damaged encrypted RAR4 and 7z headers ([#1194](https://github.com/DemianosHB/neodysk/issues/1194)) ([9fca6f9](https://github.com/DemianosHB/neodysk/commit/9fca6f924d3571e8987447819c8d8f00fb64d0c7)), closes [#2337](https://github.com/DemianosHB/neodysk/issues/2337)
* **queue:** prevent playback gaps after importing unevenly split files ([#1124](https://github.com/DemianosHB/neodysk/issues/1124)) ([919256c](https://github.com/DemianosHB/neodysk/commit/919256c82afa22a545d743347d5d3ba8a8994680))
* **queue:** queue and preview NZBs from an indexer on your local network ([#1162](https://github.com/DemianosHB/neodysk/issues/1162)) ([656bca7](https://github.com/DemianosHB/neodysk/commit/656bca769b1fe2f2815e79eaf65a79c5cb15bebb)), closes [#1131](https://github.com/DemianosHB/neodysk/issues/1131)
* **queue:** remeasure conflicting article layouts before import completes ([#1121](https://github.com/DemianosHB/neodysk/issues/1121)) ([d5734c2](https://github.com/DemianosHB/neodysk/commit/d5734c2bbfc5d2eaaa9b5d070050848fe17536ec)), closes [#1098](https://github.com/DemianosHB/neodysk/issues/1098)
* **stream:** play the clicked episode, start packed releases faster and keep direct play going through stalls ([#1219](https://github.com/DemianosHB/neodysk/issues/1219)) ([ac8c3c7](https://github.com/DemianosHB/neodysk/commit/ac8c3c70ea9db67bca2d78dd8f9d5ec834954a9b))
* **ui:** ask before deleting and report success only when it happened ([#1163](https://github.com/DemianosHB/neodysk/issues/1163)) ([a171020](https://github.com/DemianosHB/neodysk/commit/a171020a68cb4b2c523d275456d572d5e22ffcc4))
* **ui:** delete confirmations and repair bucket messages show readable text in every language ([#1240](https://github.com/DemianosHB/neodysk/issues/1240)) ([d1cfaf0](https://github.com/DemianosHB/neodysk/commit/d1cfaf00014b12d300fe6591f33d95737b7f02d5))
* **ui:** editing lists in Settings no longer overwrites changes made elsewhere ([#1228](https://github.com/DemianosHB/neodysk/issues/1228)) ([88a7d61](https://github.com/DemianosHB/neodysk/commit/88a7d6138cba221f31f6191def3a2a2a9ab5aeda))
* **ui:** fit Recommendations on phones and translate the Arr and Performance texts ([#1170](https://github.com/DemianosHB/neodysk/issues/1170)) ([542e9af](https://github.com/DemianosHB/neodysk/commit/542e9af740bcb5678af859f906063d43949d12d6)), closes [#1142](https://github.com/DemianosHB/neodysk/issues/1142)
* **ui:** keep cleared numbers and edits made during a settings save ([#1210](https://github.com/DemianosHB/neodysk/issues/1210)) ([069e26c](https://github.com/DemianosHB/neodysk/commit/069e26cae15ab34d5172ef7a5e93e1d9ba6e7363))
* **ui:** keep provider and Arr editors from overwriting or losing changes ([d2f0264](https://github.com/DemianosHB/neodysk/commit/d2f026483281f47a598d6c81d37c81d6fdc21076)), closes [#2387](https://github.com/DemianosHB/neodysk/issues/2387)
* **ui:** keep the settings page in place when the category changes ([#1125](https://github.com/DemianosHB/neodysk/issues/1125)) ([e748413](https://github.com/DemianosHB/neodysk/commit/e74841361b73bf795bc0dbe78aed77ffc71aec9d))
* **ui:** make settings and read traces easier to use on phones and with a keyboard ([#1245](https://github.com/DemianosHB/neodysk/issues/1245)) ([08026e2](https://github.com/DemianosHB/neodysk/commit/08026e24a62deea3d1a45ca329a13eefab13c720)), closes [#2386](https://github.com/DemianosHB/neodysk/issues/2386)
* **ui:** mark sampling gaps under the read-ahead overview ([#1252](https://github.com/DemianosHB/neodysk/issues/1252)) ([d2c8093](https://github.com/DemianosHB/neodysk/commit/d2c8093e2633429c412bd2c4d445d48c68784b03)), closes [#1249](https://github.com/DemianosHB/neodysk/issues/1249) [#2401](https://github.com/DemianosHB/neodysk/issues/2401)
* **ui:** provider and Arr edits are no longer lost or overwrite other changes ([#1244](https://github.com/DemianosHB/neodysk/issues/1244)) ([d2f0264](https://github.com/DemianosHB/neodysk/commit/d2f026483281f47a598d6c81d37c81d6fdc21076))
* **ui:** release notes no longer show raw link markup ([#1242](https://github.com/DemianosHB/neodysk/issues/1242)) ([eadba87](https://github.com/DemianosHB/neodysk/commit/eadba87254ee96738539d475b000598c694919ec))
* **ui:** settings keep your edits when a save fails and no longer overwrite changes made elsewhere ([#1226](https://github.com/DemianosHB/neodysk/issues/1226)) ([2751ab8](https://github.com/DemianosHB/neodysk/commit/2751ab845b80349e247a6264a2abbbd032e6205e))
* **ui:** settings save exactly what you type ([#1130](https://github.com/DemianosHB/neodysk/issues/1130)) ([884b281](https://github.com/DemianosHB/neodysk/commit/884b2818583548dbaf93b789d24b4f3c21b2feef))
* **ui:** show texts instead of message IDs and fill the missing translations ([d1cfaf0](https://github.com/DemianosHB/neodysk/commit/d1cfaf00014b12d300fe6591f33d95737b7f02d5)), closes [#2382](https://github.com/DemianosHB/neodysk/issues/2382)


### Performance Improvements

* **par2:** repair several missing pieces faster and with less CPU ([#1192](https://github.com/DemianosHB/neodysk/issues/1192)) ([f639dc7](https://github.com/DemianosHB/neodysk/commit/f639dc7246de69246f52539714e49affb56c2de4)), closes [#2353](https://github.com/DemianosHB/neodysk/issues/2353)
* **stream:** deliver the first bytes sooner after import ([#1119](https://github.com/DemianosHB/neodysk/issues/1119)) ([f9cf72c](https://github.com/DemianosHB/neodysk/commit/f9cf72c8761d4c1d85bd1cd5d3e7eb9df60189db)), closes [#1097](https://github.com/DemianosHB/neodysk/issues/1097)

## [3.0.0](https://github.com/DemianosHB/neodysk/compare/v2.10.0...v3.0.0) (2026-12-21)


### ⚠ BREAKING CHANGES

* **api:** enforce byte budgets for provider speed tests ([#1061](https://github.com/DemianosHB/neodysk/issues/1061))

### Features

* **api:** enforce byte budgets for provider speed tests ([#1061](https://github.com/DemianosHB/neodysk/issues/1061)) ([540f624](https://github.com/DemianosHB/neodysk/commit/540f62494920eadb2270b265dce56051f094a4cc))
* **api:** Prometheus and support packs show the server's own runtime load and scheduler lag ([#1079](https://github.com/DemianosHB/neodysk/issues/1079)) ([4563c3d](https://github.com/DemianosHB/neodysk/commit/4563c3d07a817ec1f73b26d10d1ce94b147b0b68))
* **auth:** the sign-in page counts down a lockout and re-enables sign-in when it ends ([#1069](https://github.com/DemianosHB/neodysk/issues/1069)) ([823b73c](https://github.com/DemianosHB/neodysk/commit/823b73c34f464ac3d30ee95cd9380fcf1372a649))
* **backup:** embed bucket-only repairs and ask before restoring past the repair quota ([58e458d](https://github.com/DemianosHB/neodysk/commit/58e458dae360b964bad386161b154f904f19345b))
* **backup:** embed bucket-only repairs and confirm restores past the repair quota ([#1026](https://github.com/DemianosHB/neodysk/issues/1026)) ([58e458d](https://github.com/DemianosHB/neodysk/commit/58e458dae360b964bad386161b154f904f19345b))
* **config:** add the par2_bucket settings and the par2-bucket experiment ([#1011](https://github.com/DemianosHB/neodysk/issues/1011)) ([e1cdf16](https://github.com/DemianosHB/neodysk/commit/e1cdf1671f07868fc765905d16ce5d8315802ab1))
* **db:** add the repair bucket catalog ([#1000](https://github.com/DemianosHB/neodysk/issues/1000)) ([557ae90](https://github.com/DemianosHB/neodysk/commit/557ae906f7711e554bcd00a5af7be0f3ab2d642d))
* **maintenance:** fetch recovery data into the repair bucket ([#1025](https://github.com/DemianosHB/neodysk/issues/1025)) ([a9f1200](https://github.com/DemianosHB/neodysk/commit/a9f1200599694c022e39b535600f3270f4a9f0ad))
* **nntp:** add a typed repair storage outage error ([#1001](https://github.com/DemianosHB/neodysk/issues/1001)) ([a0b9582](https://github.com/DemianosHB/neodysk/commit/a0b9582f3e3dd7258180a14922ea7fc0cebffe8f))
* **nntp:** budget the provider bytes of one run ([#1022](https://github.com/DemianosHB/neodysk/issues/1022)) ([80d5841](https://github.com/DemianosHB/neodysk/commit/80d5841007386fd4455d369c8f2b0e5958ae6484))
* **notifications:** report provider outages and recoveries ([b66ad69](https://github.com/DemianosHB/neodysk/commit/b66ad6901a9d25d2c3e64e21722ec9366e93572d))
* **notifications:** tell me when a provider is down and when it is back ([#968](https://github.com/DemianosHB/neodysk/issues/968)) ([b66ad69](https://github.com/DemianosHB/neodysk/commit/b66ad6901a9d25d2c3e64e21722ec9366e93572d))
* **par2:** keep critical packets and selected recovery rows for archiving ([#1021](https://github.com/DemianosHB/neodysk/issues/1021)) ([06f81fe](https://github.com/DemianosHB/neodysk/commit/06f81fea7513719231153199a65251f4546c54ab))
* **provider-test:** run speed tests on the production workers with playback priority ([#1072](https://github.com/DemianosHB/neodysk/issues/1072)) ([d91e754](https://github.com/DemianosHB/neodysk/commit/d91e754d861cf089886e54644e045086c699a685))
* **queue:** hidden imports can be shown again, a mark can be undone, and Overview opens the Arr issues ([#1070](https://github.com/DemianosHB/neodysk/issues/1070)) ([3d8ad4f](https://github.com/DemianosHB/neodysk/commit/3d8ad4f4293ec267237e018d9f9e00e6da77eacb))
* **queue:** read kept recovery packets and capture the ones a repair reads ([#1023](https://github.com/DemianosHB/neodysk/issues/1023)) ([c1c7279](https://github.com/DemianosHB/neodysk/commit/c1c727945cfed1488032df7b82685f8aa043af50))
* **repair:** add the S3 bucket transport and connection test ([#1012](https://github.com/DemianosHB/neodysk/issues/1012)) ([ed72e03](https://github.com/DemianosHB/neodysk/commit/ed72e03cac492a2e2553ad025420a88f3d15b1e1))
* **repair:** add the version 1 bucket object format ([#997](https://github.com/DemianosHB/neodysk/issues/997)) ([837a7ff](https://github.com/DemianosHB/neodysk/commit/837a7ffdbfc2789335dac801210ab52569130188))
* **repair:** connect the PAR2 bucket on save and at startup ([#1013](https://github.com/DemianosHB/neodysk/issues/1013)) ([0f73dc0](https://github.com/DemianosHB/neodysk/commit/0f73dc099135ccfac7bf6b476b1f40827e351b94))
* **repair:** estimate what bucket storage would move ([#1018](https://github.com/DemianosHB/neodysk/issues/1018)) ([9ce17cb](https://github.com/DemianosHB/neodysk/commit/9ce17cbed24c20aa051ba0d25b20dbf4a946c6e8))
* **repair:** keep PAR2 set indexes and recovery packets in the bucket ([#1024](https://github.com/DemianosHB/neodysk/issues/1024)) ([3f8bf2c](https://github.com/DemianosHB/neodysk/commit/3f8bf2ceb0bb91d218e7e3277609bd00945ff19c))
* **repair:** read repaired articles back from the PAR2 bucket ([#1015](https://github.com/DemianosHB/neodysk/issues/1015)) ([fc503bc](https://github.com/DemianosHB/neodysk/commit/fc503bc38b8e27ffa46d12d06fe149a207758f6e))
* **repair:** show where a file's repaired articles are kept ([#1020](https://github.com/DemianosHB/neodysk/issues/1020)) ([5584d6a](https://github.com/DemianosHB/neodysk/commit/5584d6aa3cf805eff54d48326704fa3dab2b179c))
* **repair:** trim local repair copies and detach the bucket ([#1016](https://github.com/DemianosHB/neodysk/issues/1016)) ([5d2ca02](https://github.com/DemianosHB/neodysk/commit/5d2ca02c07e8330df919af1dc03b0353f14635f2))
* **site:** add llms.txt, Markdown copies of the docs and article data for language models ([#977](https://github.com/DemianosHB/neodysk/issues/977)) ([cb0cbf7](https://github.com/DemianosHB/neodysk/commit/cb0cbf723b0f861b96e3bd21c82914425e0767ac))
* **site:** index only the English docs and sharpen search titles and descriptions ([#975](https://github.com/DemianosHB/neodysk/issues/975)) ([e1242bc](https://github.com/DemianosHB/neodysk/commit/e1242bc959cbd83b259b93e4e2addaa8ede2485a))
* **site:** show watchlists, notifications, backups and more on the home and compare pages ([#976](https://github.com/DemianosHB/neodysk/issues/976)) ([0d75f9f](https://github.com/DemianosHB/neodysk/commit/0d75f9fa2b44503d3084ce82825b86bd72d76e5a))
* **ui:** accessible webhook buttons and inline URL error on the notifications page ([#1029](https://github.com/DemianosHB/neodysk/issues/1029)) ([dfd1ba3](https://github.com/DemianosHB/neodysk/commit/dfd1ba320fa06ef0fdddbc15e763e5ec7d4543db))
* **ui:** clearer shell, player and trace pages ([#995](https://github.com/DemianosHB/neodysk/issues/995)) ([7474162](https://github.com/DemianosHB/neodysk/commit/74741629ccbe3c86058d32423969f3a60b44e67c))
* **ui:** configure and watch the repair bucket ([#1027](https://github.com/DemianosHB/neodysk/issues/1027)) ([bc848a7](https://github.com/DemianosHB/neodysk/commit/bc848a71ce724e8dbd9d25416cf22b4f19f06182))
* **ui:** find settings faster with a Playback & streaming group and search ([#1052](https://github.com/DemianosHB/neodysk/issues/1052)) ([34ded83](https://github.com/DemianosHB/neodysk/commit/34ded83ecf1b3f342858c1505ba6198c31aaa185))
* **ui:** find settings faster with a streaming group and search ([34ded83](https://github.com/DemianosHB/neodysk/commit/34ded83ecf1b3f342858c1505ba6198c31aaa185))
* **ui:** group the main menu by task ([#1051](https://github.com/DemianosHB/neodysk/issues/1051)) ([544dc93](https://github.com/DemianosHB/neodysk/commit/544dc93a270e5091a70d17ca3a5939b752f28f6d))
* **ui:** group the primary navigation by task ([544dc93](https://github.com/DemianosHB/neodysk/commit/544dc93a270e5091a70d17ca3a5939b752f28f6d))
* **ui:** group Watchdog attempts by click, with an Only failures filter and Pause ([3e3055e](https://github.com/DemianosHB/neodysk/commit/3e3055e7b32d5a7e1b80a04375329a5a3e91e60e)), closes [#1032](https://github.com/DemianosHB/neodysk/issues/1032)
* **ui:** move providers between levels from the menu ([#998](https://github.com/DemianosHB/neodysk/issues/998)) ([b0e8db9](https://github.com/DemianosHB/neodysk/commit/b0e8db9d7f1f43c303f3212fc5fe31315e279ebd))
* **ui:** name webhooks in the notification row buttons and say a missing URL under its field ([dfd1ba3](https://github.com/DemianosHB/neodysk/commit/dfd1ba320fa06ef0fdddbc15e763e5ec7d4543db))
* **ui:** organize Library health around user tasks ([#1049](https://github.com/DemianosHB/neodysk/issues/1049)) ([0c171cf](https://github.com/DemianosHB/neodysk/commit/0c171cf0c41b1beedb0ce1072118303e60ab73a5))
* **ui:** Overview shows operational warnings first and links to diagnosis pages ([#1050](https://github.com/DemianosHB/neodysk/issues/1050)) ([059793d](https://github.com/DemianosHB/neodysk/commit/059793da6be155c6d733f027b0fdedc296a17d7e))
* **ui:** put operational warnings before the star notice on Overview ([059793d](https://github.com/DemianosHB/neodysk/commit/059793da6be155c6d733f027b0fdedc296a17d7e))
* **ui:** readable System Sessions on phones, with a /system#sessions anchor ([fc1bc30](https://github.com/DemianosHB/neodysk/commit/fc1bc3041d9648bb27e713a4953943a523031e54)), closes [#1033](https://github.com/DemianosHB/neodysk/issues/1033)
* **ui:** System Sessions is readable on phones and /system#sessions links to it ([#1047](https://github.com/DemianosHB/neodysk/issues/1047)) ([fc1bc30](https://github.com/DemianosHB/neodysk/commit/fc1bc3041d9648bb27e713a4953943a523031e54))
* **ui:** Watchdog groups the attempts of one play click, with Only failures and Pause ([#1046](https://github.com/DemianosHB/neodysk/issues/1046)) ([3e3055e](https://github.com/DemianosHB/neodysk/commit/3e3055e7b32d5a7e1b80a04375329a5a3e91e60e))


### Bug Fixes

* **api:** describe the runtime metrics for the current_thread primary runtime ([a5ad861](https://github.com/DemianosHB/neodysk/commit/a5ad861a4107ae58b90450d2db10daefed5038a6))
* **api:** finished-import notifications are grouped in 30-second windows ([#992](https://github.com/DemianosHB/neodysk/issues/992)) ([8aa2303](https://github.com/DemianosHB/neodysk/commit/8aa2303771bd66c0a98a20dc2f354a635e2b01a0))
* **api:** group completed import notifications in 30-second windows ([8aa2303](https://github.com/DemianosHB/neodysk/commit/8aa2303771bd66c0a98a20dc2f354a635e2b01a0))
* **api:** runtime metrics describe the single-thread primary runtime and its I/O shards correctly ([#1082](https://github.com/DemianosHB/neodysk/issues/1082)) ([a5ad861](https://github.com/DemianosHB/neodysk/commit/a5ad861a4107ae58b90450d2db10daefed5038a6))
* **api:** unknown admin API paths answer JSON instead of a WebDAV password prompt ([#990](https://github.com/DemianosHB/neodysk/issues/990)) ([c020221](https://github.com/DemianosHB/neodysk/commit/c020221cfee2392b6b3052e1cda40e358d9c1c25))
* **arr:** keep downloads that another Arr still links to ([#1114](https://github.com/DemianosHB/neodysk/issues/1114)) ([aaeae4c](https://github.com/DemianosHB/neodysk/commit/aaeae4c2abf42c93cce7a0501bb64b3cdaa20eaf))
* **ci:** set temperature to 1.0 for PR-Agent so Mistral 5 accepts requests with reasoning_effort ([#1080](https://github.com/DemianosHB/neodysk/issues/1080)) ([d816f24](https://github.com/DemianosHB/neodysk/commit/d816f24dbd90a800957a631d0c8a6ce886b651aa))
* **deps:** bump UI dependencies ([#1113](https://github.com/DemianosHB/neodysk/issues/1113)) ([ece3127](https://github.com/DemianosHB/neodysk/commit/ece31279aab15099ae5bbf7bdcce81a154bedc80))
* **deps:** bump zip to 9.10.0 ([#1108](https://github.com/DemianosHB/neodysk/issues/1108)) ([2c1428a](https://github.com/DemianosHB/neodysk/commit/2c1428a2518a7f67523e7aa7e0f3fc4db773936b))
* **docker:** image installs Ubuntu security updates and drops the unused pebble binary ([#1078](https://github.com/DemianosHB/neodysk/issues/1078)) ([fd30fb5](https://github.com/DemianosHB/neodysk/commit/fd30fb58915bb4665d297ce77723484e929c7fb5))
* **docker:** install Ubuntu security updates in the runtime stage and drop the unused pebble binary ([fd30fb5](https://github.com/DemianosHB/neodysk/commit/fd30fb58915bb4665d297ce77723484e929c7fb5))
* **health:** replacement history rows show the verdict before the file path ([#1068](https://github.com/DemianosHB/neodysk/issues/1068)) ([7b55ec0](https://github.com/DemianosHB/neodysk/commit/7b55ec00f816a910129fb613efc157a7e4285d82))
* **import:** retry migration probes blocked by provider quotas ([#1115](https://github.com/DemianosHB/neodysk/issues/1115)) ([febaa64](https://github.com/DemianosHB/neodysk/commit/febaa64c66eb789b4d4c0c692a2103d050861996))
* **mount:** FUSE playback no longer serves or caches unverified partial articles ([#991](https://github.com/DemianosHB/neodysk/issues/991)) ([aaddebe](https://github.com/DemianosHB/neodysk/commit/aaddebefeaf6257be3f62b7bd9fdb3225b8e2b08))
* **mount:** FUSE readers only get CRC-verified whole articles ([aaddebe](https://github.com/DemianosHB/neodysk/commit/aaddebefeaf6257be3f62b7bd9fdb3225b8e2b08))
* **mount:** reads show the full app name instead of one cut off at 15 characters ([#1066](https://github.com/DemianosHB/neodysk/issues/1066)) ([217d769](https://github.com/DemianosHB/neodysk/commit/217d7691c4222ce0d7e5efe350e8dfe7d567d733))
* **nntp:** do not lock the pool state twice when a connect finishes during shutdown ([15eed80](https://github.com/DemianosHB/neodysk/commit/15eed80f8a3b8e8a561a4fff407dccabd0744326))
* **nntp:** no deadlock when a connect finishes while the runtime shuts down ([#972](https://github.com/DemianosHB/neodysk/issues/972)) ([15eed80](https://github.com/DemianosHB/neodysk/commit/15eed80f8a3b8e8a561a4fff407dccabd0744326))
* **nntp:** nudge admission when a queued download request is cancelled ([aeb4f48](https://github.com/DemianosHB/neodysk/commit/aeb4f485439001b30ca06ea6f34df56318133897))
* **nntp:** prevent playback delays when a cancelled request leaves a download slot free ([#1107](https://github.com/DemianosHB/neodysk/issues/1107)) ([aeb4f48](https://github.com/DemianosHB/neodysk/commit/aeb4f485439001b30ca06ea6f34df56318133897))
* **nntp:** saving provider settings no longer exceeds connection limits ([e1a2b22](https://github.com/DemianosHB/neodysk/commit/e1a2b2227cc2014c8a5ffc26c174832e73bc038e))
* **nntp:** saving provider settings no longer exceeds connection limits or pauses the provider ([#993](https://github.com/DemianosHB/neodysk/issues/993)) ([e1a2b22](https://github.com/DemianosHB/neodysk/commit/e1a2b2227cc2014c8a5ffc26c174832e73bc038e))
* **par2:** don't deduplicate UNICODE_NAME packets in chunked reader ([#1048](https://github.com/DemianosHB/neodysk/issues/1048)) ([1236065](https://github.com/DemianosHB/neodysk/commit/12360657a384b11f2d093fb65b8d124727faedad))
* **par2:** keep filenames consistent when PAR2 metadata repeats ([#1110](https://github.com/DemianosHB/neodysk/issues/1110)) ([abe7180](https://github.com/DemianosHB/neodysk/commit/abe7180c95cb3c88db3266e89644c46399a9396e))
* **play:** wait only briefly for the queued import of another release ([#970](https://github.com/DemianosHB/neodysk/issues/970)) ([5d518be](https://github.com/DemianosHB/neodysk/commit/5d518bef6139753fe5a1420aeb8bfe503d89dc01))
* **provider-test:** skip a port that resets the handshake instead of failing the tune ([449ecd8](https://github.com/DemianosHB/neodysk/commit/449ecd8d2a8e1b23e0bb04ddb6594c88b1616446))
* **providers:** tuning skips a port that resets the connection ([#971](https://github.com/DemianosHB/neodysk/issues/971)) ([449ecd8](https://github.com/DemianosHB/neodysk/commit/449ecd8d2a8e1b23e0bb04ddb6594c88b1616446))
* **queue:** filter all finished history entries with finished_after_ms ([df41842](https://github.com/DemianosHB/neodysk/commit/df418421d6a73ee7b2bf75108f7d1792b0403d43))
* **queue:** healthy re-uploads that reuse a replaced release name now import ([#1074](https://github.com/DemianosHB/neodysk/issues/1074)) ([56b698d](https://github.com/DemianosHB/neodysk/commit/56b698d539df70b3563992b37fb4fa00233b358b))
* **queue:** import healthy re-uploads that reuse a replaced release name ([56b698d](https://github.com/DemianosHB/neodysk/commit/56b698d539df70b3563992b37fb4fa00233b358b))
* **queue:** imports with a damaged last article no longer publish a broken file ([#1111](https://github.com/DemianosHB/neodysk/issues/1111)) ([bc02fbc](https://github.com/DemianosHB/neodysk/commit/bc02fbc1131d88221a1c9016e73c68faee638998))
* **queue:** Mark all as seen also hides failed imports ([#967](https://github.com/DemianosHB/neodysk/issues/967)) ([df41842](https://github.com/DemianosHB/neodysk/commit/df418421d6a73ee7b2bf75108f7d1792b0403d43))
* **queue:** retain failed tail BODY probes through output mapping ([bc02fbc](https://github.com/DemianosHB/neodysk/commit/bc02fbc1131d88221a1c9016e73c68faee638998))
* **stream:** keep playback from ending early when the last article times out ([#1112](https://github.com/DemianosHB/neodysk/issues/1112)) ([89e0223](https://github.com/DemianosHB/neodysk/commit/89e022327f9d14114f837e9184752b181e155e9d))
* **stream:** retry the final article once after a transfer timeout ([89e0223](https://github.com/DemianosHB/neodysk/commit/89e022327f9d14114f837e9184752b181e155e9d))
* **ui:** aligned logs and stable colors in Stats ([#999](https://github.com/DemianosHB/neodysk/issues/999)) ([bfe1cce](https://github.com/DemianosHB/neodysk/commit/bfe1cceae0a1d50aabf0393bbd78bdc90a0f3c5a))
* **ui:** clearer Database and Backups settings ([#1002](https://github.com/DemianosHB/neodysk/issues/1002)) ([41706b9](https://github.com/DemianosHB/neodysk/commit/41706b9debb8d7c22ad5a1a53992c3b0a7a0b2bb))
* **ui:** explain maintenance job rules on the card ([#1008](https://github.com/DemianosHB/neodysk/issues/1008)) ([fdef05d](https://github.com/DemianosHB/neodysk/commit/fdef05d59fa552dc647ba4394a10cbe3e90d11d6))
* **ui:** health page readable on phones ([#996](https://github.com/DemianosHB/neodysk/issues/996)) ([f68a235](https://github.com/DemianosHB/neodysk/commit/f68a235e35ec701f3c3267b437a4400cd40b1bb4))
* **ui:** keep Files rows readable on phones ([#1010](https://github.com/DemianosHB/neodysk/issues/1010)) ([b472ab9](https://github.com/DemianosHB/neodysk/commit/b472ab970db4b9dc369a08cc5f21b3b4ee192980))
* **ui:** keep the page readable to screen readers while the account menu is open ([#1109](https://github.com/DemianosHB/neodysk/issues/1109)) ([e75a040](https://github.com/DemianosHB/neodysk/commit/e75a040db9bbc2bb019faafd4d24740e60733a4d))
* **ui:** keyboard focus is visible, dialogs return focus, and light-theme switches and sliders are readable ([#994](https://github.com/DemianosHB/neodysk/issues/994)) ([77f627b](https://github.com/DemianosHB/neodysk/commit/77f627bfc2b694e8806a07c0282a281cb10802bb))
* **ui:** list imported links as separate rows in Library ([#1007](https://github.com/DemianosHB/neodysk/issues/1007)) ([840e037](https://github.com/DemianosHB/neodysk/commit/840e037e64f50b6388c833ba61b4bdc2c2a68a13))
* **ui:** name the sidebar version link by its visible text and show empty table heads at full strength ([2fa2956](https://github.com/DemianosHB/neodysk/commit/2fa2956a12228a388b658fcfb09fc20067fa6e0c))
* **ui:** screen readers read the sidebar version link by its visible text; empty Health tables keep full-strength column names ([#1077](https://github.com/DemianosHB/neodysk/issues/1077)) ([2fa2956](https://github.com/DemianosHB/neodysk/commit/2fa2956a12228a388b658fcfb09fc20067fa6e0c))
* **ui:** show watchdog failure details on narrow screens ([80b1681](https://github.com/DemianosHB/neodysk/commit/80b16811341b240bda541df54a0445e91be9ee4d)), closes [#1031](https://github.com/DemianosHB/neodysk/issues/1031)
* **ui:** summarize the import report on Overview ([#1009](https://github.com/DemianosHB/neodysk/issues/1009)) ([da04b48](https://github.com/DemianosHB/neodysk/commit/da04b48708a5fee026b69199ae3eb53eab06463d))
* **ui:** visible focus, focus return and readable light-theme controls ([77f627b](https://github.com/DemianosHB/neodysk/commit/77f627bfc2b694e8806a07c0282a281cb10802bb))
* **ui:** watchdog failure details are readable on phones ([#1045](https://github.com/DemianosHB/neodysk/issues/1045)) ([80b1681](https://github.com/DemianosHB/neodysk/commit/80b16811341b240bda541df54a0445e91be9ee4d))
* **ui:** What's new and release notes show closes references as links, not raw Markdown ([#1065](https://github.com/DemianosHB/neodysk/issues/1065)) ([ca84136](https://github.com/DemianosHB/neodysk/commit/ca84136c7b92dbc81c4630bea2282488c39f6804))


### Performance Improvements

* keep playback running when the log folder is slow or stalled ([#1073](https://github.com/DemianosHB/neodysk/issues/1073)) ([14f51d4](https://github.com/DemianosHB/neodysk/commit/14f51d47813a70c5b82abf8f3c6b4c690da03d60))
* **nntp:** add dedicated current_thread I/O runtime for NNTP sockets ([#1062](https://github.com/DemianosHB/neodysk/issues/1062)) ([e4f7336](https://github.com/DemianosHB/neodysk/commit/e4f733628faaabc34affed25026895e489c79574))
* **nntp:** cut streaming CPU usage by keeping provider I/O on one core ([#1071](https://github.com/DemianosHB/neodysk/issues/1071)) ([5ebce58](https://github.com/DemianosHB/neodysk/commit/5ebce589b9c343826237712d9033c4f49c968c6a))
* **nntp:** drive provider connections over the unbuffered TLS transport ([#2281](https://github.com/DemianosHB/neodysk/issues/2281)) ([#1106](https://github.com/DemianosHB/neodysk/issues/1106)) ([fc8b9d8](https://github.com/DemianosHB/neodysk/commit/fc8b9d8ddeac4a98346ac07877a108aeee1cf89a))
* **nntp:** migrate live NNTP sockets between I/O shards ([#1042](https://github.com/DemianosHB/neodysk/issues/1042)) ([51fe495](https://github.com/DemianosHB/neodysk/commit/51fe4959aaaf7da33eb67f9c62c2903d958d28fc))
* **nntp:** migrate live provider sockets between I/O shards under load ([#1067](https://github.com/DemianosHB/neodysk/issues/1067)) ([51fe495](https://github.com/DemianosHB/neodysk/commit/51fe4959aaaf7da33eb67f9c62c2903d958d28fc))
* **nntp:** run provider I/O on dedicated current_thread shards ([#1042](https://github.com/DemianosHB/neodysk/issues/1042)) ([a2a6ac1](https://github.com/DemianosHB/neodysk/commit/a2a6ac131c027003bd123275d2b3b993cc3bd03e))
* **nntp:** run provider I/O on dedicated single-thread shards ([#1063](https://github.com/DemianosHB/neodysk/issues/1063)) ([a2a6ac1](https://github.com/DemianosHB/neodysk/commit/a2a6ac131c027003bd123275d2b3b993cc3bd03e))
* **queue:** bound synchronous import STAT probes and skip RAR5 tail scans ([d082795](https://github.com/DemianosHB/neodysk/commit/d082795bf0399eb08a5157461be831a76cf3d5a5))
* **queue:** imports of large releases probe fewer articles and skip RAR5 tail scans ([#1076](https://github.com/DemianosHB/neodysk/issues/1076)) ([d082795](https://github.com/DemianosHB/neodysk/commit/d082795bf0399eb08a5157461be831a76cf3d5a5))
* **stream:** cut wasted provider traffic and speed up seeks when skipping through files ([#1043](https://github.com/DemianosHB/neodysk/issues/1043)) ([#1085](https://github.com/DemianosHB/neodysk/issues/1085)) ([0756996](https://github.com/DemianosHB/neodysk/commit/07569964b5109ee3993d10a02e20f7c193e4f322))
* **ui:** the web UI loads faster — scripts, styles and pages go out gzipped ([#1064](https://github.com/DemianosHB/neodysk/issues/1064)) ([83a98af](https://github.com/DemianosHB/neodysk/commit/83a98af84187a4e624b9bd046b361693988cb519))


### Documentation

* **config:** document the process environment variables ([#974](https://github.com/DemianosHB/neodysk/issues/974)) ([236ce09](https://github.com/DemianosHB/neodysk/commit/236ce0931055b8f18a195d41cc6ccf4780b997cb))
* **config:** document the process environment variables and the admin provisioning variables ([236ce09](https://github.com/DemianosHB/neodysk/commit/236ce0931055b8f18a195d41cc6ccf4780b997cb))

## [2.10.0](https://github.com/DemianosHB/neodysk/compare/v2.9.0...v2.10.0) (2026-12-18)


### Features

* **db:** let admins delete the saved SQLite copy after switching to PostgreSQL ([#896](https://github.com/DemianosHB/neodysk/issues/896)) ([27bbb97](https://github.com/DemianosHB/neodysk/commit/27bbb9748575bef7b65ca360f4fcff53b49e2b5c))
* **health:** show why repair cleanup paused and how to resolve it ([#939](https://github.com/DemianosHB/neodysk/issues/939)) ([befd803](https://github.com/DemianosHB/neodysk/commit/befd803030687898195569df1e880f5de14bc9b8))
* **play:** list running cold starts on System → Sessions ([#958](https://github.com/DemianosHB/neodysk/issues/958)) ([cef472d](https://github.com/DemianosHB/neodysk/commit/cef472d6194d7b323d57c529228bca6c7dc8bc37))
* **play:** log a cold start and say how a failed head read failed ([#918](https://github.com/DemianosHB/neodysk/issues/918)) ([b85bf1b](https://github.com/DemianosHB/neodysk/commit/b85bf1bc6d873b9d53bf71da9ab09e3f814354cb))
* **queue:** mark completed imports as seen without deleting history ([#950](https://github.com/DemianosHB/neodysk/issues/950)) ([dc87599](https://github.com/DemianosHB/neodysk/commit/dc8759921879f4f13cf078eea722cb2c1f2ca363)), closes [#926](https://github.com/DemianosHB/neodysk/issues/926)
* **watchlists:** decline Overseerr/Jellyseerr requests that were given up ([#929](https://github.com/DemianosHB/neodysk/issues/929)) ([25fd7c9](https://github.com/DemianosHB/neodysk/commit/25fd7c945893ebd607784ba5c54273bafbcd5093))
* **watchlists:** Overseerr/Jellyseerr show a queued request as processing ([#930](https://github.com/DemianosHB/neodysk/issues/930)) ([d976693](https://github.com/DemianosHB/neodysk/commit/d9766930a990368ffa2d872baaf1ab8692a84413))
* **watchlists:** route Overseerr/Jellyseerr requests to search profiles per user ([#931](https://github.com/DemianosHB/neodysk/issues/931)) ([e6fa202](https://github.com/DemianosHB/neodysk/commit/e6fa20252fb0e5d248b14097e47a08d7ec16e72b))
* **watchlists:** search 4K Overseerr/Jellyseerr requests with their own profile ([#928](https://github.com/DemianosHB/neodysk/issues/928)) ([19613b8](https://github.com/DemianosHB/neodysk/commit/19613b80fedb504e61128e8505f40f511e0bb079))
* **watchlists:** test the Overseerr/Jellyseerr connection before saving ([#927](https://github.com/DemianosHB/neodysk/issues/927)) ([85564ef](https://github.com/DemianosHB/neodysk/commit/85564ef16ad36f4ba03387a01352776c6b435c91))
* **watchlists:** turn approved Overseerr and Jellyseerr requests into prepared or queued releases ([#904](https://github.com/DemianosHB/neodysk/issues/904)) ([3b51d8b](https://github.com/DemianosHB/neodysk/commit/3b51d8b121d8ab01039a2ef7e1fea6d1473f7f6b))


### Bug Fixes

* **backup:** reject unknown fields in the restore request body ([#873](https://github.com/DemianosHB/neodysk/issues/873)) ([adead8c](https://github.com/DemianosHB/neodysk/commit/adead8c5419a48fb0c94f8dcee783d6d7c3271d3))
* **ci:** link SBOM release assets via releases/download URL ([f7f4fc9](https://github.com/DemianosHB/neodysk/commit/f7f4fc9ec228f0e24555d13d233f2f9f80013c8f))
* **ci:** SBOM-Links in Release Notes auf releases/download zeigen lassen ([#872](https://github.com/DemianosHB/neodysk/issues/872)) ([f7f4fc9](https://github.com/DemianosHB/neodysk/commit/f7f4fc9ec228f0e24555d13d233f2f9f80013c8f))
* **health:** keep files available between playback requests ([#899](https://github.com/DemianosHB/neodysk/issues/899)) ([d00c350](https://github.com/DemianosHB/neodysk/commit/d00c35053336c2dc4e2f85221c604e62127ecfe4)), closes [#882](https://github.com/DemianosHB/neodysk/issues/882)
* **library:** convert links without overwriting files they did not write ([#900](https://github.com/DemianosHB/neodysk/issues/900)) ([607566e](https://github.com/DemianosHB/neodysk/commit/607566e9a1350f00111c24dfd9e94944d9840b4b))
* **nntp:** let provider tuning verify capacity and drain all pools ([c7fff7f](https://github.com/DemianosHB/neodysk/commit/c7fff7f7d49d2f79a93d019b2615a3a3459751c4)), closes [#955](https://github.com/DemianosHB/neodysk/issues/955)
* **nntp:** provider tuning checks the account connection limit and closes other connections while it runs ([#960](https://github.com/DemianosHB/neodysk/issues/960)) ([c7fff7f](https://github.com/DemianosHB/neodysk/commit/c7fff7f7d49d2f79a93d019b2615a3a3459751c4))
* **notifications:** confirm Discord receipts, handle Pushover 400s, blank messages and Retry-After ([#953](https://github.com/DemianosHB/neodysk/issues/953)) ([6bf7658](https://github.com/DemianosHB/neodysk/commit/6bf765865d68bf1197a91b2f7c0e617d9edc0bc5)), closes [#923](https://github.com/DemianosHB/neodysk/issues/923)
* **par2:** free repair space while keeping database rollback available ([#894](https://github.com/DemianosHB/neodysk/issues/894)) ([49ab5be](https://github.com/DemianosHB/neodysk/commit/49ab5be578bf38a75e07afc389df85d6305031a7))
* **par2:** stop a PAR2 repair that cannot succeed without reading the whole release ([#935](https://github.com/DemianosHB/neodysk/issues/935)) ([60c18e0](https://github.com/DemianosHB/neodysk/commit/60c18e0df2c5de43cec4fd0f276c247010b8a4f4))
* **play:** a failed mid-file read on a first click answers its own 503 ([#956](https://github.com/DemianosHB/neodysk/issues/956)) ([ba636a7](https://github.com/DemianosHB/neodysk/commit/ba636a7469b9d6973a3d6fda958bfcd421e45d65))
* **play:** a probe past a file's real end gets its real size instead of switching releases ([#936](https://github.com/DemianosHB/neodysk/issues/936)) ([ae475fb](https://github.com/DemianosHB/neodysk/commit/ae475fbd3dfe2f1aa59c8f5fc91ae7004d253e32))
* **play:** answer 416 for a range past the measured end of a direct stream ([ae475fb](https://github.com/DemianosHB/neodysk/commit/ae475fbd3dfe2f1aa59c8f5fc91ae7004d253e32)), closes [#916](https://github.com/DemianosHB/neodysk/issues/916)
* **play:** direct play no longer fails or ends early when the NZB claims a larger file ([#934](https://github.com/DemianosHB/neodysk/issues/934)) ([4de633e](https://github.com/DemianosHB/neodysk/commit/4de633efec8ffa148684872b327ca174b45fdb97))
* **play:** hedge backups, exact failover entries, one effective size and the real videoSize ([#954](https://github.com/DemianosHB/neodysk/issues/954)) ([c310f2a](https://github.com/DemianosHB/neodysk/commit/c310f2a78e17de750ed3efac3f6e12f90cd094bc))
* **play:** keep an archive inspection running when the click that started it ends ([#913](https://github.com/DemianosHB/neodysk/issues/913)) ([965af50](https://github.com/DemianosHB/neodysk/commit/965af5064363d7e3ae1e1c08d002b869a61676fb))
* **play:** name the cause when the NZB could not be fetched from the indexer ([#917](https://github.com/DemianosHB/neodysk/issues/917)) ([68ef5f4](https://github.com/DemianosHB/neodysk/commit/68ef5f473c2b5977d6cd0f7890195c7e76ab6729))
* **play:** release a play key when its leader goes away without answering ([#912](https://github.com/DemianosHB/neodysk/issues/912)) ([b6f292b](https://github.com/DemianosHB/neodysk/commit/b6f292bbb9deef43f0aa30d16cdbeb77a8f331fb))
* **play:** show the release age for Watchtower-verified releases ([#959](https://github.com/DemianosHB/neodysk/issues/959)) ([415742b](https://github.com/DemianosHB/neodysk/commit/415742b71e2b5374a9c88719ca460c6d6c14ccf4))
* **queue:** a waiting import continues as soon as its PAR2 repair ends ([#949](https://github.com/DemianosHB/neodysk/issues/949)) ([9b2ae9d](https://github.com/DemianosHB/neodysk/commit/9b2ae9dce8a97a03d51e9e62440e1ff262e5b3de)), closes [#921](https://github.com/DemianosHB/neodysk/issues/921)
* **stream:** logs name why a read ended before any byte was served ([#919](https://github.com/DemianosHB/neodysk/issues/919)) ([5e073f0](https://github.com/DemianosHB/neodysk/commit/5e073f0dffe984f0742b42d69752bc65fad0c828))
* **stream:** name the state when no segment serves a read position ([#916](https://github.com/DemianosHB/neodysk/issues/916)) ([5e073f0](https://github.com/DemianosHB/neodysk/commit/5e073f0dffe984f0742b42d69752bc65fad0c828))
* **workflows:** use the provider's actual DeepSeek model id ([#889](https://github.com/DemianosHB/neodysk/issues/889)) ([49307ce](https://github.com/DemianosHB/neodysk/commit/49307ce58e1fc137b2071e900f316bb8ff685fe2))


### Performance Improvements

* **import:** keep a small LRU of decoded altmount stores instead of one ([#875](https://github.com/DemianosHB/neodysk/issues/875)) ([051da63](https://github.com/DemianosHB/neodysk/commit/051da63181d40971fcfdc91b942797ca8eacf4bb))


### Documentation

* **workflows:** require checking the documented key name before adding a row ([ad282da](https://github.com/DemianosHB/neodysk/commit/ad282da6398c6658896ae4c20bdcb5f6e5367627))

## [2.9.0](https://github.com/DemianosHB/neodysk/compare/v2.8.0...v2.9.0) (2026-12-17)


### Features

* **addon:** Nuvio and AIOStreams no longer list releases known to be dead ([#804](https://github.com/DemianosHB/neodysk/issues/804)) ([aa93278](https://github.com/DemianosHB/neodysk/commit/aa932782b80a73ceaf7dc5f7c1a3249d2830651b))
* **addon:** per-person addon access tokens that can be revoked alone ([#819](https://github.com/DemianosHB/neodysk/issues/819)) ([c933b35](https://github.com/DemianosHB/neodysk/commit/c933b35fcd3bf7b7d08d46684b0c165ca08bc5bf))
* **addon:** put the resolution into the stream name ([#787](https://github.com/DemianosHB/neodysk/issues/787)) ([d5ece6c](https://github.com/DemianosHB/neodysk/commit/d5ece6cad5b03be121b71c24998509cdd667df82))
* **addon:** stream entries carry the behavior hints AIOStreams reads ([#789](https://github.com/DemianosHB/neodysk/issues/789)) ([fb04faf](https://github.com/DemianosHB/neodysk/commit/fb04faf26c044b647b4bece8cc84429674f76d0d))
* **auth:** add a user role that can request and fix content but not change settings ([#817](https://github.com/DemianosHB/neodysk/issues/817)) ([374f3d0](https://github.com/DemianosHB/neodysk/commit/374f3d09ab0cc1fd9de63f9e9cf6da3fb9276a86))
* **auth:** sign in with a code from an authenticator app (two-factor) ([#822](https://github.com/DemianosHB/neodysk/issues/822)) ([25b1962](https://github.com/DemianosHB/neodysk/commit/25b1962e8c7dde4f9a26d2926a1c3cdae1fa2734))
* **auth:** sign in with a passkey (WebAuthn) ([#826](https://github.com/DemianosHB/neodysk/issues/826)) ([c90cf3d](https://github.com/DemianosHB/neodysk/commit/c90cf3db513cb8570e159de82cdc38e7a6b4e607))
* **auth:** warn that local sign-in covers Docker containers and limit it to chosen networks ([#778](https://github.com/DemianosHB/neodysk/issues/778)) ([49b62ee](https://github.com/DemianosHB/neodysk/commit/49b62ee0598f0ab3903db9599bbff0db0140b2e6))
* **auth:** widen play tokens from 64 to 128 bits ([#776](https://github.com/DemianosHB/neodysk/issues/776)) ([17bfdf2](https://github.com/DemianosHB/neodysk/commit/17bfdf2ee152a86329aa48e23c567b112e820748))
* **backup:** copy backups off-site to S3 or WebDAV ([#835](https://github.com/DemianosHB/neodysk/issues/835)) ([4f2f040](https://github.com/DemianosHB/neodysk/commit/4f2f040d955c56972043e6655e9ccdc588fbbe15))
* **backup:** encrypt backups with an age passphrase ([#825](https://github.com/DemianosHB/neodysk/issues/825)) ([4511bc2](https://github.com/DemianosHB/neodysk/commit/4511bc2ad7132ac4dca7ae6b169f665c87cd13f7))
* **backup:** encrypt PostgreSQL dumps with the backup passphrase ([#839](https://github.com/DemianosHB/neodysk/issues/839)) ([33960d2](https://github.com/DemianosHB/neodysk/commit/33960d202245210a564b1f1206c0dc070dfd2c76))
* **docker:** Elfhosted compose template and setup guide ([#837](https://github.com/DemianosHB/neodysk/issues/837)) ([9002522](https://github.com/DemianosHB/neodysk/commit/9002522fab107bce80555ef9648f330634589829))
* **docker:** install neodysk from a template on Unraid, TrueNAS SCALE and Synology ([#824](https://github.com/DemianosHB/neodysk/issues/824)) ([bfd941b](https://github.com/DemianosHB/neodysk/commit/bfd941be3d5b299c98872a940eef384238944488))
* **import:** apply a Decypharr snapshot to a fresh install ([#860](https://github.com/DemianosHB/neodysk/issues/860)) ([c803719](https://github.com/DemianosHB/neodysk/commit/c8037197e7e57476a583bc9041c5942dd52e5e1d))
* **import:** Decypharr files play and seek correctly, and strict health reads check imported layouts ([#785](https://github.com/DemianosHB/neodysk/issues/785)) ([43d014e](https://github.com/DemianosHB/neodysk/commit/43d014e6ad4f5c48b2fe00173f163f12cd4a5985))
* **import:** keep signed Decypharr STRM links playing after migration ([#866](https://github.com/DemianosHB/neodysk/issues/866)) ([c19c7fe](https://github.com/DemianosHB/neodysk/commit/c19c7fe7db4a20e1bfc87a8b634aa392197312f4))
* **import:** migrate a Decypharr library at startup and retire its symlinks ([#861](https://github.com/DemianosHB/neodysk/issues/861)) ([e5b4519](https://github.com/DemianosHB/neodysk/commit/e5b45198fe6cec11133d194dc251bc8219beb1ec))
* **import:** refresh only the imported folder on Plex, Jellyfin and Emby ([#803](https://github.com/DemianosHB/neodysk/issues/803)) ([2818e10](https://github.com/DemianosHB/neodysk/commit/2818e104e153e1a89588fe3bcc4ad8ba05df53bc))
* **import:** report what a Decypharr library can migrate to infinidysk ([2213fb9](https://github.com/DemianosHB/neodysk/commit/2213fb94f66deeaa1f50d66cb9b2d1fee74185a8))
* **import:** report what a Decypharr library can migrate to neodysk ([#781](https://github.com/DemianosHB/neodysk/issues/781)) ([2213fb9](https://github.com/DemianosHB/neodysk/commit/2213fb94f66deeaa1f50d66cb9b2d1fee74185a8))
* **import:** verify playback and seeking for Decypharr files ([43d014e](https://github.com/DemianosHB/neodysk/commit/43d014e6ad4f5c48b2fe00173f163f12cd4a5985))
* **notifications:** send to Discord, Slack, Telegram and Pushover ([#805](https://github.com/DemianosHB/neodysk/issues/805)) ([e71c5e4](https://github.com/DemianosHB/neodysk/commit/e71c5e41673011a3f4da2190af996ca633729622))
* **overview:** show who is watching on Plex, Jellyfin and Emby ([#806](https://github.com/DemianosHB/neodysk/issues/806)) ([527a530](https://github.com/DemianosHB/neodysk/commit/527a5301f682dd1be9e41fd1c2460fbf0c932a92))
* **queue:** list new releases from indexer RSS feeds and enqueue them with one click ([#755](https://github.com/DemianosHB/neodysk/issues/755)) ([1a4c285](https://github.com/DemianosHB/neodysk/commit/1a4c285cb37a7095b8603ff440bf434b851c94d0))
* **search:** reuse a recent search for repeated stream requests ([#786](https://github.com/DemianosHB/neodysk/issues/786)) ([6c13a1b](https://github.com/DemianosHB/neodysk/commit/6c13a1b8f52b3e9981618375a56a8bc1730de1de))
* **security:** alert on sign-in from a new device or address ([#848](https://github.com/DemianosHB/neodysk/issues/848)) ([0e5d748](https://github.com/DemianosHB/neodysk/commit/0e5d7482cb942f0af5bb5746687368c2b9340ad0))
* **security:** block addresses after repeated failed sign-ins ([#845](https://github.com/DemianosHB/neodysk/issues/845)) ([0ac80e1](https://github.com/DemianosHB/neodysk/commit/0ac80e1cfb0d686f47e2a69444093743a166a5d9))
* **security:** send baseline HTTP security headers ([#846](https://github.com/DemianosHB/neodysk/issues/846)) ([d2b1b1f](https://github.com/DemianosHB/neodysk/commit/d2b1b1fdcd4fbec75839d15cf50d9e3a7c9d9d14))
* **ui:** make the web UI installable on a phone's home screen ([#808](https://github.com/DemianosHB/neodysk/issues/808)) ([a0d95bf](https://github.com/DemianosHB/neodysk/commit/a0d95bfe05c6b42891bd3222abb3f967c8730390))
* **ui:** show Decypharr import status and symlink retirement ([#863](https://github.com/DemianosHB/neodysk/issues/863)) ([85292fe](https://github.com/DemianosHB/neodysk/commit/85292fe565be3b2f285879192ca32d98aaec078c)), closes [#841](https://github.com/DemianosHB/neodysk/issues/841)
* **ui:** translation workflow and French as a new UI language ([#871](https://github.com/DemianosHB/neodysk/issues/871)) ([957221e](https://github.com/DemianosHB/neodysk/commit/957221e2ccc160b416b3635d0a3ca287296e7a72))
* **watchtower:** demote releases the player stalls on or abandons in the wanted list ([#821](https://github.com/DemianosHB/neodysk/issues/821)) ([667f9e0](https://github.com/DemianosHB/neodysk/commit/667f9e00c50cf601ec8e7520c6d4abbb775e9bb6))
* **watchtower:** pre-heal every shortlisted release so failover swaps start instantly ([#820](https://github.com/DemianosHB/neodysk/issues/820)) ([ceb7cf7](https://github.com/DemianosHB/neodysk/commit/ceb7cf7b3ade39322749795feb7634da3f6e91bd))


### Bug Fixes

* **db:** release the write lock when a database update changes nothing ([#752](https://github.com/DemianosHB/neodysk/issues/752)) ([5f1e2b5](https://github.com/DemianosHB/neodysk/commit/5f1e2b560c9bec182e6f8e22d8650b9201bf2655))
* **health:** an accepted Arr replacement is no longer lost when playback reports damage ([#869](https://github.com/DemianosHB/neodysk/issues/869)) ([dca9887](https://github.com/DemianosHB/neodysk/commit/dca98879239a950d4d86a135f2d0f25450fe7387))
* **health:** broken Sportarr downloads are kept for manual action ([#815](https://github.com/DemianosHB/neodysk/issues/815)) ([efca8e9](https://github.com/DemianosHB/neodysk/commit/efca8e9670228a8dd44e75d7c596d89bca6b7b12))
* **health:** keep playback damage visible when a health check finishes late ([#865](https://github.com/DemianosHB/neodysk/issues/865)) ([ac628d6](https://github.com/DemianosHB/neodysk/commit/ac628d6b1fe724ef5b837f8f49e41cf4180316d3))
* **import:** correct Decypharr migration readiness counts ([8caf340](https://github.com/DemianosHB/neodysk/commit/8caf34074db49f4d6ad9dbcc684aba67d2952999))
* **import:** the Decypharr migration report counts queued work, mounts and links correctly ([#783](https://github.com/DemianosHB/neodysk/issues/783)) ([8caf340](https://github.com/DemianosHB/neodysk/commit/8caf34074db49f4d6ad9dbcc684aba67d2952999))
* **mount:** no hang at startup on an old FUSE mount, and recovery after a busy shutdown ([#864](https://github.com/DemianosHB/neodysk/issues/864)) ([2dfd50e](https://github.com/DemianosHB/neodysk/commit/2dfd50e14dbe61cdf5bc4199084b599b27a3867d))
* **mount:** recover a stale FUSE mount instead of hanging at startup ([2dfd50e](https://github.com/DemianosHB/neodysk/commit/2dfd50e14dbe61cdf5bc4199084b599b27a3867d))
* **nntp:** stop stalled providers from repeatedly interrupting playback ([#868](https://github.com/DemianosHB/neodysk/issues/868)) ([d7a1b39](https://github.com/DemianosHB/neodysk/commit/d7a1b39a671a72354e7d9b9cf3a554cb88373f24))
* **par2:** keep repairs working when FUSE is unavailable ([0c45372](https://github.com/DemianosHB/neodysk/commit/0c45372332812d034a6b74eb73ef889df89dd795))
* **par2:** repairing releases with many missing pieces needs much less memory ([#782](https://github.com/DemianosHB/neodysk/issues/782)) ([b2cf6ce](https://github.com/DemianosHB/neodysk/commit/b2cf6cee122270ec774a550e0cdd5e352a409ca2))
* **par2:** repairing releases with many recovery files no longer runs out of memory during discovery ([#780](https://github.com/DemianosHB/neodysk/issues/780)) ([eb322b7](https://github.com/DemianosHB/neodysk/commit/eb322b7dab47b28c542dc84e32f15364fb53a42f))
* **par2:** repairs keep working while the FUSE mount is unavailable or refreshing ([#814](https://github.com/DemianosHB/neodysk/issues/814)) ([0c45372](https://github.com/DemianosHB/neodysk/commit/0c45372332812d034a6b74eb73ef889df89dd795))
* **play:** keep timeout fallbacks behind every real candidate and sync settings once per play request ([f226923](https://github.com/DemianosHB/neodysk/commit/f226923414e2cbc999c0129a13e93edd7454d10b)), closes [#729](https://github.com/DemianosHB/neodysk/issues/729)
* **queue:** keep misnamed or obfuscated PAR2 files out of the library ([#867](https://github.com/DemianosHB/neodysk/issues/867)) ([58bea1d](https://github.com/DemianosHB/neodysk/commit/58bea1d62b96900af704e1e99c103fa25688731b)), closes [#854](https://github.com/DemianosHB/neodysk/issues/854)
* **queue:** single-number PAR2 volumes no longer show up in the library ([#779](https://github.com/DemianosHB/neodysk/issues/779)) ([814a89b](https://github.com/DemianosHB/neodysk/commit/814a89bae99124a21fa11614cb2ed21438a2e5fc))
* **sab:** server_stats counts days, weeks and months like SABnzbd and keeps its total across restarts ([#753](https://github.com/DemianosHB/neodysk/issues/753)) ([9f08fdb](https://github.com/DemianosHB/neodysk/commit/9f08fdbde0e20250aa7d1b10563fa0cf84795421))
* **stream:** ask a ready provider first for playback hedges ([#849](https://github.com/DemianosHB/neodysk/issues/849)) ([e230559](https://github.com/DemianosHB/neodysk/commit/e2305595377ff04696cad37d52ec70f535a86702))
* **stream:** race a read-ahead body that goes silent on a working provider ([#850](https://github.com/DemianosHB/neodysk/issues/850)) ([c84da95](https://github.com/DemianosHB/neodysk/commit/c84da95fbcd77b68e83a1c5142ea9a4488d912b7))
* **ui:** page the sessions table ten rows at a time ([#788](https://github.com/DemianosHB/neodysk/issues/788)) ([379f22e](https://github.com/DemianosHB/neodysk/commit/379f22eaa6a86a993eacefc88ae0626d28c7b164))
* **ui:** show neodysk, not infinidysk, in the sidebar and on the sign-in page ([#774](https://github.com/DemianosHB/neodysk/issues/774)) ([f667da5](https://github.com/DemianosHB/neodysk/commit/f667da51ad51034ad6b526cc8246599a51655ac9))
* **unread:** end WebDAV playback at shutdown so the unread window survives restarts ([#816](https://github.com/DemianosHB/neodysk/issues/816)) ([f4d81bd](https://github.com/DemianosHB/neodysk/commit/f4d81bdf09f6ed5381671fa4494eba265d802a5c))
* update hint for neodysk releases, media server scans after import bursts ([#790](https://github.com/DemianosHB/neodysk/issues/790)) ([4e9eb92](https://github.com/DemianosHB/neodysk/commit/4e9eb92838bd17ff5ac27d50d4a263a8c271889e))


### Performance Improvements

* **import:** share a provider-sized STAT window across imports ([#818](https://github.com/DemianosHB/neodysk/issues/818)) ([6f9615b](https://github.com/DemianosHB/neodysk/commit/6f9615be904573f10c904bd4bc614de993a0c037))


### Documentation

* **play:** add the click-to-play tuning recipe for streaming clients ([#767](https://github.com/DemianosHB/neodysk/issues/767)) ([339fc19](https://github.com/DemianosHB/neodysk/commit/339fc19865d35bdc7ec6d435370871505bfdf875))
* **roadmap:** mark shipped next-wave rows as done ([#807](https://github.com/DemianosHB/neodysk/issues/807)) ([0470e03](https://github.com/DemianosHB/neodysk/commit/0470e03bcdede309d0c2c64d88608d939b34a76a))

## [2.8.0](https://github.com/DemianosHB/neodysk/compare/v2.7.1...v2.8.0) (2026-12-14)


### Features

* **api:** stable monitoring endpoint for Home Assistant and uptime monitors ([#737](https://github.com/DemianosHB/neodysk/issues/737)) ([08a79a3](https://github.com/DemianosHB/neodysk/commit/08a79a38f22aaf0af372d908d9258855b09f6131))
* **import:** carry over AES-encrypted and nested altmount files ([37f89ec](https://github.com/DemianosHB/neodysk/commit/37f89ec32d056c1024c8e96bf8195244a2e75b6f))
* **import:** carry over encrypted and nested files from altmount ([#716](https://github.com/DemianosHB/neodysk/issues/716)) ([37f89ec](https://github.com/DemianosHB/neodysk/commit/37f89ec32d056c1024c8e96bf8195244a2e75b6f))
* **import:** emit symlinks and STRM files at the same time ([#576](https://github.com/DemianosHB/neodysk/issues/576)) ([#733](https://github.com/DemianosHB/neodysk/issues/733)) ([0fcac92](https://github.com/DemianosHB/neodysk/commit/0fcac9246aca5465700cdeec81d951aced114ca9))
* **import:** import altmount installs that run on PostgreSQL ([#717](https://github.com/DemianosHB/neodysk/issues/717)) ([b0144ae](https://github.com/DemianosHB/neodysk/commit/b0144aecc7663cfef66149eb46ba57883ea38c4b))
* **library:** rescan Plex, Jellyfin and Emby libraries after an import ([#719](https://github.com/DemianosHB/neodysk/issues/719)) ([45ecea7](https://github.com/DemianosHB/neodysk/commit/45ecea7ee2d2d1d371443de1da2f5e1d92359fe9))
* **nntp:** open the breaker of a provider that only survives through hedge rescues ([#738](https://github.com/DemianosHB/neodysk/issues/738)) ([309fc13](https://github.com/DemianosHB/neodysk/commit/309fc1315a9cbe92a6aa7c1b1b31faf004da5fba))
* **nntp:** pause a provider that only keeps up through hedge rescues ([#739](https://github.com/DemianosHB/neodysk/issues/739)) ([309fc13](https://github.com/DemianosHB/neodysk/commit/309fc1315a9cbe92a6aa7c1b1b31faf004da5fba))
* **nntp:** reader-only NNTP listener with scoped tokens ([#570](https://github.com/DemianosHB/neodysk/issues/570), 3/4) ([#724](https://github.com/DemianosHB/neodysk/issues/724)) ([f762c79](https://github.com/DemianosHB/neodysk/commit/f762c7909eedd1b16fb6ca807f424e4bec827385))
* **nntp:** scoped tokens for external Usenet clients ([#721](https://github.com/DemianosHB/neodysk/issues/721)) ([ab54c20](https://github.com/DemianosHB/neodysk/commit/ab54c20ce1c641b4057d5f3fff072169109c3051))
* **play:** a failover swap to another encode keeps the play position ([#743](https://github.com/DemianosHB/neodysk/issues/743)) ([8877928](https://github.com/DemianosHB/neodysk/commit/88779288ab15251f44de58970bd9ba7d19df8a28))
* **queue:** forward unstreamable NZBs to an external SABnzbd ([#706](https://github.com/DemianosHB/neodysk/issues/706)) ([0921893](https://github.com/DemianosHB/neodysk/commit/0921893809a7d2366fd85f43676cbb18bf8ebc70))
* **queue:** guard nested archives with a cycle check and a shared depth cap ([#574](https://github.com/DemianosHB/neodysk/issues/574)) ([5005fba](https://github.com/DemianosHB/neodysk/commit/5005fba1981935d6fe37583a6eb2717719bbba48))
* **queue:** refuse archives that contain themselves and share one nesting cap ([#574](https://github.com/DemianosHB/neodysk/issues/574)) ([#731](https://github.com/DemianosHB/neodysk/issues/731)) ([5005fba](https://github.com/DemianosHB/neodysk/commit/5005fba1981935d6fe37583a6eb2717719bbba48))
* **stream:** cap the connections one playback session may use ([a849997](https://github.com/DemianosHB/neodysk/commit/a84999759600a12c582b02b47c755f9a35a9c933)), closes [#569](https://github.com/DemianosHB/neodysk/issues/569)
* **stream:** limit how many connections one stream can use ([#720](https://github.com/DemianosHB/neodysk/issues/720)) ([a849997](https://github.com/DemianosHB/neodysk/commit/a84999759600a12c582b02b47c755f9a35a9c933))
* **tls:** serve the web interface over HTTPS with a generated or your own certificate ([#722](https://github.com/DemianosHB/neodysk/issues/722)) ([928243c](https://github.com/DemianosHB/neodysk/commit/928243ca6d029ad1822db785ad26bcd5d7d48f8d))
* **ui:** first-run, security and provider checks on the recommendations page ([#702](https://github.com/DemianosHB/neodysk/issues/702)) ([65bf261](https://github.com/DemianosHB/neodysk/commit/65bf2615553143651f182b507eee178921d420e9))
* **ui:** group a player's probe reads with their playback ([5e5712f](https://github.com/DemianosHB/neodysk/commit/5e5712fe29340675f0a9031c2dd778bf42de1cbf)), closes [#709](https://github.com/DemianosHB/neodysk/issues/709)
* **ui:** recent reads and the sessions panel show a player's probes as part of its playback ([#714](https://github.com/DemianosHB/neodysk/issues/714)) ([5e5712f](https://github.com/DemianosHB/neodysk/commit/5e5712fe29340675f0a9031c2dd778bf42de1cbf))
* **web:** pin single files and whole folders from the Explorer ([#736](https://github.com/DemianosHB/neodysk/issues/736)) ([88aa53e](https://github.com/DemianosHB/neodysk/commit/88aa53e12dd16e84cc5839ce06f14e11340b17dd))
* **web:** serve neodysk below a URL base for reverse-proxy subfolders ([#577](https://github.com/DemianosHB/neodysk/issues/577)) ([f263006](https://github.com/DemianosHB/neodysk/commit/f2630066efe53e84a26b8a1df614b067c93b3286))
* **web:** serve neodysk below a URL base for reverse-proxy subfolders ([#734](https://github.com/DemianosHB/neodysk/issues/734)) ([f263006](https://github.com/DemianosHB/neodysk/commit/f2630066efe53e84a26b8a1df614b067c93b3286))


### Bug Fixes

* **db:** start every writing transaction with BEGIN IMMEDIATE on SQLite ([#745](https://github.com/DemianosHB/neodysk/issues/745)) ([2ded472](https://github.com/DemianosHB/neodysk/commit/2ded472262859cda7bd358093efffb1c57b2cfbc))
* **metrics:** updates during playback no longer restart the remove-unread recording period ([#713](https://github.com/DemianosHB/neodysk/issues/713)) ([b286158](https://github.com/DemianosHB/neodysk/commit/b286158d416624f62ef5e98179476442f0f5e54f))
* **play:** end a stalled direct-play head read at the click budget ([#740](https://github.com/DemianosHB/neodysk/issues/740)) ([3081329](https://github.com/DemianosHB/neodysk/commit/3081329ecaf69fa9c83853a980875c59636343c5))
* **vfs:** finished reads stay visible in the sessions panel instead of vanishing within seconds ([#712](https://github.com/DemianosHB/neodysk/issues/712)) ([864559d](https://github.com/DemianosHB/neodysk/commit/864559defe8d262f030b9f7c46cc4b439f885fd5))


### Performance Improvements

* **core:** look up a repeated archive key in a hash map instead of scanning ([0ad6d0c](https://github.com/DemianosHB/neodysk/commit/0ad6d0ccfacd72610aff447b2be2e601ba0bfeed))
* **core:** repeated archive keys are looked up in a hash map instead of scanned ([#715](https://github.com/DemianosHB/neodysk/issues/715)) ([0ad6d0c](https://github.com/DemianosHB/neodysk/commit/0ad6d0ccfacd72610aff447b2be2e601ba0bfeed))

## [2.7.1](https://github.com/DemianosHB/neodysk/compare/v2.7.0...v2.7.1) (2026-12-13)


### Bug Fixes

* **play:** the first play of a large, uncached release no longer fails after 8 seconds ([#692](https://github.com/DemianosHB/neodysk/issues/692)) ([86f1bf6](https://github.com/DemianosHB/neodysk/commit/86f1bf6213ab885b7791a7ff67384095a5693066))
* **watchtower:** large NZBs are now prefetched by the watchtower and preflight instead of timing out ([#697](https://github.com/DemianosHB/neodysk/issues/697)) ([de0dd62](https://github.com/DemianosHB/neodysk/commit/de0dd62ebfaa89a8bd065d3bb1dfd3a9cd178deb)), closes [#693](https://github.com/DemianosHB/neodysk/issues/693)

## [2.7.0](https://github.com/DemianosHB/neodysk/compare/v2.6.0...v2.7.0) (2026-12-13)


### Features

* **history:** list finished direct plays on the Queue page ([#668](https://github.com/DemianosHB/neodysk/issues/668)) ([f963bf4](https://github.com/DemianosHB/neodysk/commit/f963bf4d1913c78f7c679a959adea5b53a932941))
* **import:** add import-rollback to restore altmount links after the sweep ([#679](https://github.com/DemianosHB/neodysk/issues/679)) ([b470d8b](https://github.com/DemianosHB/neodysk/commit/b470d8beb43242ed453a5b3d7ccb78abf410263f))
* **import:** keep altmount symlinks and STRM links playing after the import ([#640](https://github.com/DemianosHB/neodysk/issues/640)) ([52e4358](https://github.com/DemianosHB/neodysk/commit/52e43580231bec695c7e61dd739eeb0f8496cdbc))
* **import:** rewrite leftover altmount links and retire the compatibility ([#678](https://github.com/DemianosHB/neodysk/issues/678)) ([97c89dc](https://github.com/DemianosHB/neodysk/commit/97c89dce015855d85dca76f97a9865eafbc861cc))
* **import:** warn about old altmount Arr webhooks and show the altmount sweep in the library page ([#681](https://github.com/DemianosHB/neodysk/issues/681)) ([32761d5](https://github.com/DemianosHB/neodysk/commit/32761d51a15671bddf73a66faa2216f734ce63f0))
* **play:** the next play tries another release when the player keeps giving up after the start ([#648](https://github.com/DemianosHB/neodysk/issues/648)) ([19bed84](https://github.com/DemianosHB/neodysk/commit/19bed8419a6b0065c9a10a51b1acaa87e28dec25))


### Bug Fixes

* **archive:** a malformed 7z archive can no longer make the server run out of memory ([#638](https://github.com/DemianosHB/neodysk/issues/638)) ([7c4881d](https://github.com/DemianosHB/neodysk/commit/7c4881d3e349a29d808706a86b01e271283bd56b))
* **nntp:** oversized articles use less memory and split headers obey the same length limit ([#677](https://github.com/DemianosHB/neodysk/issues/677)) ([1836696](https://github.com/DemianosHB/neodysk/commit/1836696aed5be56070981c4f706395a483256f69))
* **par2:** damaged or malicious PAR2 files no longer cause long CPU spikes ([#637](https://github.com/DemianosHB/neodysk/issues/637)) ([9abb456](https://github.com/DemianosHB/neodysk/commit/9abb45697e9996c8902bfbb5b2f75b984b9a63a8))
* **play:** first play of a new release starts reliably, and paused players keep their connection ([#644](https://github.com/DemianosHB/neodysk/issues/644)) ([be22cc8](https://github.com/DemianosHB/neodysk/commit/be22cc8c4dc0419cce9b241d00f51f6c31a06893))
* **play:** seeks keep the playing release and indexer hiccups no longer mark releases dead ([#665](https://github.com/DemianosHB/neodysk/issues/665)) ([5d4e413](https://github.com/DemianosHB/neodysk/commit/5d4e413ae3574acfafe5f67b5f472cf6163d2811))
* **queue:** a release with a damaged PAR2 index no longer fails to import media posted with a wrong size ([#655](https://github.com/DemianosHB/neodysk/issues/655)) ([443871d](https://github.com/DemianosHB/neodysk/commit/443871d6a87c2aa549d8d842acad752951ff3527))
* **queue:** cut long names before checking for reserved stems ([b5b59d3](https://github.com/DemianosHB/neodysk/commit/b5b59d34b48878933de2039248a965a092c1b9fb)), closes [#616](https://github.com/DemianosHB/neodysk/issues/616)
* **queue:** keep a corrected file length when an unrelated PAR2 index hit the rescan budget ([443871d](https://github.com/DemianosHB/neodysk/commit/443871d6a87c2aa549d8d842acad752951ff3527)), closes [#645](https://github.com/DemianosHB/neodysk/issues/645)
* **queue:** very long file names no longer shorten to a reserved Windows name ([#636](https://github.com/DemianosHB/neodysk/issues/636)) ([b5b59d3](https://github.com/DemianosHB/neodysk/commit/b5b59d34b48878933de2039248a965a092c1b9fb))
* **search:** NZB links returned by indexers now follow the same network safety rules as added URLs ([#652](https://github.com/DemianosHB/neodysk/issues/652)) ([9b4ff05](https://github.com/DemianosHB/neodysk/commit/9b4ff05fca28b1bceb2a3c98621929187664617d))
* **watchtower:** Watchtower now uses the configured proxy and refuses oversized list responses ([#650](https://github.com/DemianosHB/neodysk/issues/650)) ([6103e00](https://github.com/DemianosHB/neodysk/commit/6103e000968fdf7a0d4e907542cf13a53f2095af))
* **webdav:** repeated wrong WebDAV passwords now lock the client out for a while, like the web login ([#654](https://github.com/DemianosHB/neodysk/issues/654)) ([d94801c](https://github.com/DemianosHB/neodysk/commit/d94801cde8135ee55c3545ccede33e60ad2ed095))
* **webdav:** WebDAV passwords are no longer stored in plain text ([#684](https://github.com/DemianosHB/neodysk/issues/684)) ([7e668c9](https://github.com/DemianosHB/neodysk/commit/7e668c96be441dc980c93196585013ca54b31331))


### Performance Improvements

* **archive:** decode all LZMA streams with lzma-rust2 and bound the 7z header decoder ([#671](https://github.com/DemianosHB/neodysk/issues/671)) ([5cbf74b](https://github.com/DemianosHB/neodysk/commit/5cbf74b07366a5e764c7f0a681cefff71eff830d))
* **indexer:** reuse HTTP clients through a new shared infinidysk-http crate ([d37a356](https://github.com/DemianosHB/neodysk/commit/d37a356e8e8d730034c6ef6d12eb48b737af2478)), closes [#630](https://github.com/DemianosHB/neodysk/issues/630) [#625](https://github.com/DemianosHB/neodysk/issues/625)
* **indexer:** searches and playback start faster because connections to indexers are reused ([#649](https://github.com/DemianosHB/neodysk/issues/649)) ([d37a356](https://github.com/DemianosHB/neodysk/commit/d37a356e8e8d730034c6ef6d12eb48b737af2478))
* **play:** faster repeat plays of packed releases, larger body chunks ([#666](https://github.com/DemianosHB/neodysk/issues/666)) ([7aefb39](https://github.com/DemianosHB/neodysk/commit/7aefb39c2ef00e8d861c539e82d2b9af79364cdf))

## [2.6.0](https://github.com/DemianosHB/neodysk/compare/v2.5.0...v2.6.0) (2026-12-11)


### Features

* **api:** see where the memory goes in metrics and support packs ([#610](https://github.com/DemianosHB/neodysk/issues/610)) ([24028c2](https://github.com/DemianosHB/neodysk/commit/24028c2e4e6c3169e5f9c607f2dbce6a614a11a2))
* **deploy:** ship a ready-to-run compose template ([#614](https://github.com/DemianosHB/neodysk/issues/614)) ([86cb8f2](https://github.com/DemianosHB/neodysk/commit/86cb8f29a68e88c44d607c308d07b98b22b15182))
* **health:** direct-play reads appear in the health summary ([c195df1](https://github.com/DemianosHB/neodysk/commit/c195df100845278c30cf4efc01ba11d0145f7d98))
* **health:** direct-play streams appear in the health summary ([#528](https://github.com/DemianosHB/neodysk/issues/528)) ([c195df1](https://github.com/DemianosHB/neodysk/commit/c195df100845278c30cf4efc01ba11d0145f7d98))
* **import:** an altmount install can be imported into a fresh config ([#562](https://github.com/DemianosHB/neodysk/issues/562)) ([6740f36](https://github.com/DemianosHB/neodysk/commit/6740f36f90255fae148a3faf0fcbdefd296b6e9a))
* **import:** handed-off files and cache files follow a configurable umask ([#594](https://github.com/DemianosHB/neodysk/issues/594)) ([c162e4e](https://github.com/DemianosHB/neodysk/commit/c162e4e3479173b720b51904e948e25e0ddf6560))
* **memory:** tune the allocator, trim idle memory and warn about the memory budget ([#611](https://github.com/DemianosHB/neodysk/issues/611)) ([e033b71](https://github.com/DemianosHB/neodysk/commit/e033b71c69d0018d67c70bb5ffdab5a72a1a9173))
* **play:** a streamed release offers its sidecar subtitles ([0d5e214](https://github.com/DemianosHB/neodysk/commit/0d5e214912c4a24dd841383f5e078dec23301807))
* **play:** subtitles for a release you stream instead of download ([#533](https://github.com/DemianosHB/neodysk/issues/533)) ([0d5e214](https://github.com/DemianosHB/neodysk/commit/0d5e214912c4a24dd841383f5e078dec23301807))
* **queue:** an uploaded ZIP, RAR or 7z of NZBs queues one job per NZB ([#596](https://github.com/DemianosHB/neodysk/issues/596)) ([767939a](https://github.com/DemianosHB/neodysk/commit/767939abd8359924fc877bbf05ac70392326d45f))
* **queue:** make the download history retention configurable ([#613](https://github.com/DemianosHB/neodysk/issues/613)) ([12e0a33](https://github.com/DemianosHB/neodysk/commit/12e0a332ead101457f24eb8b36403ba254b8394e))
* **sab:** mobile SABnzbd apps connect — provider statistics and warnings are answered ([#595](https://github.com/DemianosHB/neodysk/issues/595)) ([e8e5d1a](https://github.com/DemianosHB/neodysk/commit/e8e5d1a3c677a56ba78371c50d16cbce00d156c8))
* **stream:** let the read-ahead window grow to 16 GB for high-bitrate content ([f1b734c](https://github.com/DemianosHB/neodysk/commit/f1b734cca1e4885ab6d2c46a636f36aef1ad0129))
* **stream:** the read-ahead window can now hold up to 16 GB for 4K remuxes ([#593](https://github.com/DemianosHB/neodysk/issues/593)) ([f1b734c](https://github.com/DemianosHB/neodysk/commit/f1b734cca1e4885ab6d2c46a636f36aef1ad0129))
* **ui:** move the settings recommendations to a page of their own ([508d1f0](https://github.com/DemianosHB/neodysk/commit/508d1f0f277b7c46312832f0f03d648688cd3270))
* **ui:** recommendations no longer cover the settings page ([#516](https://github.com/DemianosHB/neodysk/issues/516)) ([508d1f0](https://github.com/DemianosHB/neodysk/commit/508d1f0f277b7c46312832f0f03d648688cd3270))
* **ui:** walk a fresh install through a setup wizard ([#615](https://github.com/DemianosHB/neodysk/issues/615)) ([b6849fa](https://github.com/DemianosHB/neodysk/commit/b6849fa6f2206051bd9520491f25e98b5b56c96c))


### Bug Fixes

* a slow article's body throughput is real again instead of one capped number ([#522](https://github.com/DemianosHB/neodysk/issues/522)) ([4be6fe0](https://github.com/DemianosHB/neodysk/commit/4be6fe050caec188d1ec4a12b406ceb710741484))
* **ci:** re-check upstream history below the watermark and track perf and dependency bumps ([#554](https://github.com/DemianosHB/neodysk/issues/554)) ([a53b3cf](https://github.com/DemianosHB/neodysk/commit/a53b3cfd1da076d3f1ae7ecc4f8c2873ab38d024))
* **deps:** bump the github-actions group with 6 updates ([#558](https://github.com/DemianosHB/neodysk/issues/558)) ([6b2d291](https://github.com/DemianosHB/neodysk/commit/6b2d29174ad8f27e08dc9c79e9c07031a78291ba))
* **logs:** an Arr API key no longer appears in the log ([#523](https://github.com/DemianosHB/neodysk/issues/523)) ([8377295](https://github.com/DemianosHB/neodysk/commit/83772952dd30eafc79f6c7d0cd708803aa6a1d74))
* **mount:** shutdown waits for open files instead of leaving a dead mount ([#609](https://github.com/DemianosHB/neodysk/issues/609)) ([acc2cef](https://github.com/DemianosHB/neodysk/commit/acc2cefed7f94906a6137c5685b68c5b0318d2a0))
* **nntp:** keep a body's real transfer time in read traces ([4be6fe0](https://github.com/DemianosHB/neodysk/commit/4be6fe050caec188d1ec4a12b406ceb710741484))
* **play:** a broken release no longer starts the video with zeros ([#532](https://github.com/DemianosHB/neodysk/issues/532)) ([bb39c48](https://github.com/DemianosHB/neodysk/commit/bb39c48048204e9933d812e25e51e09fbce84fb1))
* **play:** a failover to another release no longer corrupts the running stream ([#530](https://github.com/DemianosHB/neodysk/issues/530)) ([6eb151f](https://github.com/DemianosHB/neodysk/commit/6eb151f12c6122a85805a5e699e5f2a1b62dc461))
* **play:** a probe costs nothing and the play link names the real container ([#534](https://github.com/DemianosHB/neodysk/issues/534)) ([1fa1a87](https://github.com/DemianosHB/neodysk/commit/1fa1a87d7beb608e6925cd8ee64fcb51ee7bf23a))
* **play:** a sample beside the episode no longer plays instead of the release ([#529](https://github.com/DemianosHB/neodysk/issues/529)) ([1ea8cf4](https://github.com/DemianosHB/neodysk/commit/1ea8cf4b0ad2b57c593502dde560a4c487582afc))
* **play:** a stall an hour into playback still fails over to another release ([#527](https://github.com/DemianosHB/neodysk/issues/527)) ([085e0a5](https://github.com/DemianosHB/neodysk/commit/085e0a56c38e2a215fc3f01565a74cb0e37eebc2))
* **play:** encrypted releases now stream directly when the NZB carries the password ([#524](https://github.com/DemianosHB/neodysk/issues/524)) ([b608c9f](https://github.com/DemianosHB/neodysk/commit/b608c9f3f8b3a623c2056d57eb684708fbabe17e))
* **play:** refuse a filler head instead of streaming it ([bb39c48](https://github.com/DemianosHB/neodysk/commit/bb39c48048204e9933d812e25e51e09fbce84fb1))
* **play:** stream the release, not the sample beside it ([1ea8cf4](https://github.com/DemianosHB/neodysk/commit/1ea8cf4b0ad2b57c593502dde560a4c487582afc))
* **ponytails:** resolve the markers that need no further research ([#353](https://github.com/DemianosHB/neodysk/issues/353)) ([#536](https://github.com/DemianosHB/neodysk/issues/536)) ([5e7436f](https://github.com/DemianosHB/neodysk/commit/5e7436f6b154fb7684c1cbe24ed5553a328edee7))
* **stream:** a provider that stops answering is now raced on another provider, so playback recovers faster ([#525](https://github.com/DemianosHB/neodysk/issues/525)) ([6d1a9cf](https://github.com/DemianosHB/neodysk/commit/6d1a9cf43ecb35779bf4d7e083a1ebad9569327f))
* **ui:** indexer statistics are back on the overview ([#597](https://github.com/DemianosHB/neodysk/issues/597)) ([73d513e](https://github.com/DemianosHB/neodysk/commit/73d513e119200cb93d5306cf5e1eeeec1d835383))


### Documentation

* **roadmap:** add the setup-complexity wave with filed issues ([#586](https://github.com/DemianosHB/neodysk/issues/586)) ([52c6dbe](https://github.com/DemianosHB/neodysk/commit/52c6dbeaf1eadcccde1e128d4a0cb4f76c6cd60d))
* **roadmap:** mark the December 2026 research wave as implemented ([#564](https://github.com/DemianosHB/neodysk/issues/564)) ([dd41d4d](https://github.com/DemianosHB/neodysk/commit/dd41d4d662f815ca17506d1f4f7fa8fde8734617))
* **roadmap:** rescope [#578](https://github.com/DemianosHB/neodysk/issues/578) to manual pin ergonomics ([#587](https://github.com/DemianosHB/neodysk/issues/587)) ([0192516](https://github.com/DemianosHB/neodysk/commit/01925167671d33d0175554783deba5b9766e1009))

## [2.5.0](https://github.com/DemianosHB/neodysk/compare/v2.4.0...v2.5.0) (2026-12-09)


### Features

* a read trace measures each provider body's own throughput ([9ea7483](https://github.com/DemianosHB/neodysk/commit/9ea74832e102e82bd90c7a9bfc598162596d2c23))
* **arr:** clear Arr queue entries that can never be imported ([#508](https://github.com/DemianosHB/neodysk/issues/508)) ([83ba7c3](https://github.com/DemianosHB/neodysk/commit/83ba7c3679dc1cc325a045dda79f89504f21fb36))
* **arr:** remove Arr queue entries that can never be imported ([83ba7c3](https://github.com/DemianosHB/neodysk/commit/83ba7c3679dc1cc325a045dda79f89504f21fb36))
* **import:** analyze each STRM import and write the Kodi sidecar beside it ([d560071](https://github.com/DemianosHB/neodysk/commit/d560071cd5aa54c1958099153a335925932703d9)), closes [#321](https://github.com/DemianosHB/neodysk/issues/321)
* **import:** see what an altmount install would carry over before migrating it ([#500](https://github.com/DemianosHB/neodysk/issues/500)) ([59fc2c6](https://github.com/DemianosHB/neodysk/commit/59fc2c6f19f541866df284c244fe1de3f24fcc6a))
* **import:** STRM imports can be analyzed up front, so Kodi and the Explorer show duration and codecs ([#485](https://github.com/DemianosHB/neodysk/issues/485)) ([d560071](https://github.com/DemianosHB/neodysk/commit/d560071cd5aa54c1958099153a335925932703d9))
* **library:** a dead library link can be searched again instead of being removed ([#507](https://github.com/DemianosHB/neodysk/issues/507)) ([5116474](https://github.com/DemianosHB/neodysk/commit/5116474a6f2a48edfe59cae89f1144ec18bb9b6d))
* **library:** embedded subtitles extract once, cache on disk and never hold a client in silence ([#480](https://github.com/DemianosHB/neodysk/issues/480)) ([e1b4702](https://github.com/DemianosHB/neodysk/commit/e1b470268bffbd278c6a52f277d2d9f3f3152927))
* **mount, webdav:** a refused write is now visible in the log and in notifications ([#509](https://github.com/DemianosHB/neodysk/issues/509)) ([9ad4849](https://github.com/DemianosHB/neodysk/commit/9ad48490dae0c3a152b4bf29088eb7cf65ebfcfb))
* **mount, webdav:** report every write the read-only share refuses ([9ad4849](https://github.com/DemianosHB/neodysk/commit/9ad48490dae0c3a152b4bf29088eb7cf65ebfcfb))
* **mount:** delete downloads from the FUSE mount, for categories no Arr uses ([#497](https://github.com/DemianosHB/neodysk/issues/497)) ([de2afb0](https://github.com/DemianosHB/neodysk/commit/de2afb0810d359ed87f1d9edc1b06d3fcb1ea4a8))
* **mount:** FUSE clients delete downloads in categories no Arr uses ([de2afb0](https://github.com/DemianosHB/neodysk/commit/de2afb0810d359ed87f1d9edc1b06d3fcb1ea4a8))
* **queue:** a season pack arrives one episode at a time, in Sonarr's layout ([#510](https://github.com/DemianosHB/neodysk/issues/510)) ([362e46e](https://github.com/DemianosHB/neodysk/commit/362e46ebce6b65f73cd08e00e9885724852fbe4e))
* **queue:** an NZB preview shows what an import would publish before you queue it ([#486](https://github.com/DemianosHB/neodysk/issues/486)) ([f9db808](https://github.com/DemianosHB/neodysk/commit/f9db80842cc256cb909b7af821010f2d0a3150af))
* read traces show each article's own throughput, so a slow provider stands out ([#475](https://github.com/DemianosHB/neodysk/issues/475)) ([9ea7483](https://github.com/DemianosHB/neodysk/commit/9ea74832e102e82bd90c7a9bfc598162596d2c23))
* **sab:** NZB fetches can be limited to your indexers' hosts and hosts you allow ([#505](https://github.com/DemianosHB/neodysk/issues/505)) ([feae386](https://github.com/DemianosHB/neodysk/commit/feae386db2cd1acc1a5082aef492bee29d31c657))
* **sab:** Sonarr and Radarr work with SABnzbd's default URL base ([#483](https://github.com/DemianosHB/neodysk/issues/483)) ([32a6bf5](https://github.com/DemianosHB/neodysk/commit/32a6bf50dff0690b40017ba22cca042990b0d3f5))
* **stream:** the read-ahead rescue window is a performance setting ([#476](https://github.com/DemianosHB/neodysk/issues/476)) ([b69b78f](https://github.com/DemianosHB/neodysk/commit/b69b78f50e5741ff7da8a8528ca06c5fa53c8555))
* **ui:** best-practice settings recommendations panel, strictly opt-in ([#511](https://github.com/DemianosHB/neodysk/issues/511)) ([c1f56d2](https://github.com/DemianosHB/neodysk/commit/c1f56d22eeafb5104ffcdd9c9a6225847ba8d474))
* **webdav:** delete downloads from a file manager, for categories no Arr uses ([#496](https://github.com/DemianosHB/neodysk/issues/496)) ([5dbe9bc](https://github.com/DemianosHB/neodysk/commit/5dbe9bcf87a27660a1de2a9a7a966aab216b6b9f))


### Bug Fixes

* **deps:** bump the npm minor/patch group in the UI ([db2a36c](https://github.com/DemianosHB/neodysk/commit/db2a36c7a32f5804b23bf7d5988ca09eee10469b))
* **deps:** patch updates for the UI fonts, React Query and Radix ([#498](https://github.com/DemianosHB/neodysk/issues/498)) ([db2a36c](https://github.com/DemianosHB/neodysk/commit/db2a36c7a32f5804b23bf7d5988ca09eee10469b))
* **health:** encrypted releases are checked against the bytes a player gets ([#503](https://github.com/DemianosHB/neodysk/issues/503)) ([3273c87](https://github.com/DemianosHB/neodysk/commit/3273c871c8857d41f2eb67378652297f2d1f125c))
* **nntp:** a provider that used up its quota no longer makes missing articles look unavailable ([#495](https://github.com/DemianosHB/neodysk/issues/495)) ([2b4a5d8](https://github.com/DemianosHB/neodysk/commit/2b4a5d8bd0806dced2afca9d50fac832f8396f20))
* **nntp:** a spent provider quota no longer masks missing articles elsewhere ([2b4a5d8](https://github.com/DemianosHB/neodysk/commit/2b4a5d8bd0806dced2afca9d50fac832f8396f20))
* **stream:** a seek or a new player no longer waits behind another player's read-ahead ([#502](https://github.com/DemianosHB/neodysk/issues/502)) ([20cc492](https://github.com/DemianosHB/neodysk/commit/20cc4921c3348876c80c003b6819807e56106c2a))
* **stream:** playback no longer stalls on a slow article further ahead in the window ([#474](https://github.com/DemianosHB/neodysk/issues/474)) ([3a0b262](https://github.com/DemianosHB/neodysk/commit/3a0b2627f06af9963436ea8e87201219492655cf))
* **stream:** playback recovers in about a second when a provider goes silent mid-article ([#481](https://github.com/DemianosHB/neodysk/issues/481)) ([f902e93](https://github.com/DemianosHB/neodysk/commit/f902e935c4fc72c2b5bdd50b70bde1837f9d1670))
* **stream:** recover quickly when a provider goes silent mid-article ([f902e93](https://github.com/DemianosHB/neodysk/commit/f902e935c4fc72c2b5bdd50b70bde1837f9d1670))
* **stream:** seeks and new streams no longer wait behind read-ahead ([20cc492](https://github.com/DemianosHB/neodysk/commit/20cc4921c3348876c80c003b6819807e56106c2a))

## [2.4.0](https://github.com/DemianosHB/neodysk/compare/v2.3.0...v2.4.0) (2026-12-08)


### Features

* **adapters:** native NZB streams for players with their own Usenet engine ([#457](https://github.com/DemianosHB/neodysk/issues/457)) ([d3d875d](https://github.com/DemianosHB/neodysk/commit/d3d875df9f82f718a91469e9185e03243f9c4f42))
* **addon:** configure the Stremio addon profile while installing ([0c7dd21](https://github.com/DemianosHB/neodysk/commit/0c7dd215d22f05a95809cd3ef0d28e35c1ef8aad))
* **addon:** pick the search profile while installing the Stremio addon ([#462](https://github.com/DemianosHB/neodysk/issues/462)) ([0c7dd21](https://github.com/DemianosHB/neodysk/commit/0c7dd215d22f05a95809cd3ef0d28e35c1ef8aad))
* **addon:** search the profile's indexers from inside the player ([4c271a7](https://github.com/DemianosHB/neodysk/commit/4c271a7b6a836dde790d2da1e490c4d57eda9fd7)), closes [#318](https://github.com/DemianosHB/neodysk/issues/318)
* **addon:** search your indexers from inside the Stremio player ([#460](https://github.com/DemianosHB/neodysk/issues/460)) ([4c271a7](https://github.com/DemianosHB/neodysk/commit/4c271a7b6a836dde790d2da1e490c4d57eda9fd7))
* **api:** PATCH /api/v1/settings with revision and 409 on stale writes ([#466](https://github.com/DemianosHB/neodysk/issues/466)) ([f66f7c2](https://github.com/DemianosHB/neodysk/commit/f66f7c206d22e14ab2d0c6bfb0584459f6c7473a))
* **health:** an album's or book's replacement is linked to the track it replaced ([#464](https://github.com/DemianosHB/neodysk/issues/464)) ([a006319](https://github.com/DemianosHB/neodysk/commit/a006319193c0f7c3677ab5438e34c0bb9648758e))
* **library:** subtitles as WebDAV/FUSE files and a Stremio subtitles resource ([#422](https://github.com/DemianosHB/neodysk/issues/422)) ([6ab01f9](https://github.com/DemianosHB/neodysk/commit/6ab01f95adce1deba63cc327d8358ffe3f2faaa6))
* **play:** a renamed release plays from what you have, and every click counts ([#432](https://github.com/DemianosHB/neodysk/issues/432)) ([44c2331](https://github.com/DemianosHB/neodysk/commit/44c2331cb6c82e9756682d77f49079a25ecc9977))
* **play:** content-group history match, coalesced-click records and an event-driven in-flight wait ([#388](https://github.com/DemianosHB/neodysk/issues/388)) ([44c2331](https://github.com/DemianosHB/neodysk/commit/44c2331cb6c82e9756682d77f49079a25ecc9977))
* **play:** validators, If-Range and play metrics on the direct-play response ([#387](https://github.com/DemianosHB/neodysk/issues/387)) ([1888075](https://github.com/DemianosHB/neodysk/commit/1888075b77b38d06fb88a67cd8857c6f322691af))
* **play:** validators, save-as name and outcome metrics on the direct-play response ([#431](https://github.com/DemianosHB/neodysk/issues/431)) ([1888075](https://github.com/DemianosHB/neodysk/commit/1888075b77b38d06fb88a67cd8857c6f322691af))
* **queue:** RAR volumes stored in an encrypted archive become one video ([#467](https://github.com/DemianosHB/neodysk/issues/467)) ([5aa8496](https://github.com/DemianosHB/neodysk/commit/5aa84962eb4d89eb44179caf4037d138dc41c178))
* **ui:** the Arr and performance screens speak German ([#450](https://github.com/DemianosHB/neodysk/issues/450)) ([e848b4c](https://github.com/DemianosHB/neodysk/commit/e848b4c2d7e35ffb844d4d6ab65113f2f72804cf))
* **ui:** the explorer, health and queue pages speak German ([#434](https://github.com/DemianosHB/neodysk/issues/434)) ([3ab401d](https://github.com/DemianosHB/neodysk/commit/3ab401dad5cbf2a04da2fff715862760e780abdb))
* **ui:** the fork settings panels speak German ([#447](https://github.com/DemianosHB/neodysk/issues/447)) ([f89c953](https://github.com/DemianosHB/neodysk/commit/f89c9537a2ef3676754645f237dedbbcaa32f25f))
* **ui:** the notification webhook settings speak German ([#444](https://github.com/DemianosHB/neodysk/issues/444)) ([2c96153](https://github.com/DemianosHB/neodysk/commit/2c961533ee2d9ae2e3b4725b31a5b937dbcf7cf7))
* **ui:** the overview, statistics, system and maintenance screens speak German ([#442](https://github.com/DemianosHB/neodysk/issues/442)) ([0741e5e](https://github.com/DemianosHB/neodysk/commit/0741e5e4cb8e7f71dbc3d745444d9dec5b70b259))
* **ui:** the provider screens speak German ([#449](https://github.com/DemianosHB/neodysk/issues/449)) ([2e736b2](https://github.com/DemianosHB/neodysk/commit/2e736b2c1a5c8c90b73dddd4bca483f965125a8e))
* **ui:** the search and watchdog pages speak German ([#441](https://github.com/DemianosHB/neodysk/issues/441)) ([6073193](https://github.com/DemianosHB/neodysk/commit/607319342096b12ccd629bf36efc06525585e662))
* **ui:** the settings and library screens speak German ([#451](https://github.com/DemianosHB/neodysk/issues/451)) ([02d8774](https://github.com/DemianosHB/neodysk/commit/02d8774152fa28a5ffda839aa8cf9c918b897156))
* **ui:** the setup, database, backup and PAR2 screens speak German ([#433](https://github.com/DemianosHB/neodysk/issues/433)) ([a5eb00d](https://github.com/DemianosHB/neodysk/commit/a5eb00de128f4181b4000d1db3dec07fb83deb13))
* **ui:** the tracing and player screens speak German ([#435](https://github.com/DemianosHB/neodysk/issues/435)) ([991662f](https://github.com/DemianosHB/neodysk/commit/991662f2d4447f0eb218a3ad1a8290a292cc48a2))
* **ui:** the warden panel speaks German ([#446](https://github.com/DemianosHB/neodysk/issues/446)) ([b652746](https://github.com/DemianosHB/neodysk/commit/b65274638a944485ded0a90b5b3a5c76c07c97c8))
* **ui:** the watchtower page speaks German ([#445](https://github.com/DemianosHB/neodysk/issues/445)) ([05554d2](https://github.com/DemianosHB/neodysk/commit/05554d2ce4a4c53d799faff5509fe88c1065124c))


### Bug Fixes

* a reassigned Arr file keeps its symlink and a silent provider fails over in seconds ([#456](https://github.com/DemianosHB/neodysk/issues/456)) ([0c82a55](https://github.com/DemianosHB/neodysk/commit/0c82a55d20542f362a4f44a4dae84adf0902c707))
* **bench:** create parent directories for --json report output ([#458](https://github.com/DemianosHB/neodysk/issues/458)) ([8288006](https://github.com/DemianosHB/neodysk/commit/828800663928cac2d784a3405d3c8dbf5ddcadf4))
* **health:** check the container of a file joined from encrypted pieces ([#465](https://github.com/DemianosHB/neodysk/issues/465)) ([aa56c67](https://github.com/DemianosHB/neodysk/commit/aa56c67af54aeb3a401c890519bd11f411efea55))
* **play:** archive-packed releases start playing without re-measuring their volumes ([#427](https://github.com/DemianosHB/neodysk/issues/427)) ([4b6bb5d](https://github.com/DemianosHB/neodysk/commit/4b6bb5d7f5a1811a58f7d70aa8e77930d8f713ca))
* **play:** repeat clicks on unstreamable archive releases skip the re-inspection ([#428](https://github.com/DemianosHB/neodysk/issues/428)) ([16dbe7c](https://github.com/DemianosHB/neodysk/commit/16dbe7c220db5b07c7d3eadd653377a7975d8803))
* **stream:** a blocked read's fetch outranks parallel read-ahead bulk for a download permit ([#429](https://github.com/DemianosHB/neodysk/issues/429)) ([e19062f](https://github.com/DemianosHB/neodysk/commit/e19062fd0ced2b13dcf4f44015e9af406b553fcd))
* **stream:** end silent provider bodies and race a cold window's head ([b90af4e](https://github.com/DemianosHB/neodysk/commit/b90af4ee0955a41916500fe14360af90ae813dc9))
* **stream:** playback no longer stalls on a silent provider connection ([#426](https://github.com/DemianosHB/neodysk/issues/426)) ([b90af4e](https://github.com/DemianosHB/neodysk/commit/b90af4ee0955a41916500fe14360af90ae813dc9))
* **ui:** a play read says Play, not WebDAV ([#461](https://github.com/DemianosHB/neodysk/issues/461)) ([c9da2c2](https://github.com/DemianosHB/neodysk/commit/c9da2c2bb3e6656c82cd8cfc74e353b063f27735))
* **ui:** the interface says neodysk everywhere ([#452](https://github.com/DemianosHB/neodysk/issues/452)) ([0c67abb](https://github.com/DemianosHB/neodysk/commit/0c67abbee5c0ff927cddc06456a3bec129f1a09d))


### Documentation

* **agents:** require every UI change to be translatable ([#448](https://github.com/DemianosHB/neodysk/issues/448)) ([012ebea](https://github.com/DemianosHB/neodysk/commit/012ebea7dbbc66ab51a5e47787d9a5721243974b))
* **ui:** mark the i18n conversion complete in DESIGN.md and the lint config ([#453](https://github.com/DemianosHB/neodysk/issues/453)) ([5ccfe57](https://github.com/DemianosHB/neodysk/commit/5ccfe5724f122c4591108d9bab740cc5eef4a887))


### Build System

* **yenc:** replace rapidyenc with simd-yenc and remove the CMake build ([5800956](https://github.com/DemianosHB/neodysk/commit/58009567babe09d2808d0ca9fa665c82d6f6fbab)), closes [#132](https://github.com/DemianosHB/neodysk/issues/132)
* **yenc:** replace rapidyenc with the simd-yenc Rust crate ([#430](https://github.com/DemianosHB/neodysk/issues/430)) ([5800956](https://github.com/DemianosHB/neodysk/commit/58009567babe09d2808d0ca9fa665c82d6f6fbab))

## [2.3.0](https://github.com/DemianosHB/neodysk/compare/v2.2.0...v2.3.0) (2026-12-06)


### Features

* **api:** meaningful AIOStreams/Nuvio stream labels, stable play URLs and live session diagnostics ([#421](https://github.com/DemianosHB/neodysk/issues/421)) ([c37934f](https://github.com/DemianosHB/neodysk/commit/c37934f24572d10189fa3a9987631b5a3454a8dc))
* **api:** port upstream API browser at /api/v1/docs ([#2089](https://github.com/DemianosHB/neodysk/issues/2089)) ([#377](https://github.com/DemianosHB/neodysk/issues/377)) ([b8f867f](https://github.com/DemianosHB/neodysk/commit/b8f867f9c68510c45f9130d25f9282d4878c48c0))
* **api:** richer addon stream entries, stable play URLs and session diagnostics ([c37934f](https://github.com/DemianosHB/neodysk/commit/c37934f24572d10189fa3a9987631b5a3454a8dc))
* **library:** pin files to the disk cache ("keep on disk") ([#397](https://github.com/DemianosHB/neodysk/issues/397)) ([5ebdb30](https://github.com/DemianosHB/neodysk/commit/5ebdb30710c98599cef2a0a48d254bab5d6c5fef))
* **metrics:** /metrics now reports cache, hedge and per-read latency series ([#408](https://github.com/DemianosHB/neodysk/issues/408)) ([e62a7e4](https://github.com/DemianosHB/neodysk/commit/e62a7e4bee4afcc3b2355120a02a73046f9a30b3))
* **metrics:** extend /metrics with cache, hedge and per-read hot-path series ([e62a7e4](https://github.com/DemianosHB/neodysk/commit/e62a7e4bee4afcc3b2355120a02a73046f9a30b3))
* **sab:** port upstream SABnzbd API browser docs ([#2090](https://github.com/DemianosHB/neodysk/issues/2090)) ([#378](https://github.com/DemianosHB/neodysk/issues/378)) ([f33f0a8](https://github.com/DemianosHB/neodysk/commit/f33f0a89df71d4f4eab409f5f8397dd1b897ccab))
* **ui:** port upstream German admin UI with language choice in the account menu ([#2109](https://github.com/DemianosHB/neodysk/issues/2109)) ([#417](https://github.com/DemianosHB/neodysk/issues/417)) ([c90b686](https://github.com/DemianosHB/neodysk/commit/c90b6865873ec5c7abf3e79b9988010abc85abf4))


### Bug Fixes

* **db:** port upstream SQLite WAL cleanup fix ([#2078](https://github.com/DemianosHB/neodysk/issues/2078)) ([#374](https://github.com/DemianosHB/neodysk/issues/374)) ([7461904](https://github.com/DemianosHB/neodysk/commit/74619043b3565b1750bb55ce4ee941171f785a05))
* **deps:** bump minimatch from 11.0.9 to 11.0.10 in /ui (upstream [#2100](https://github.com/DemianosHB/neodysk/issues/2100)) ([c2bf465](https://github.com/DemianosHB/neodysk/commit/c2bf46578149067f29f0d7a11236790af0515e7a))
* **deps:** bump the cargo-minor-patch group with 2 updates (upstream [#2099](https://github.com/DemianosHB/neodysk/issues/2099)) ([4c10a82](https://github.com/DemianosHB/neodysk/commit/4c10a82ed96032195f6099e8100a0aa3bb3d4238))
* **deps:** port upstream cargo-minor-patch bump — jiff 1.1.0 and rustls 0.23.48 ([#2099](https://github.com/DemianosHB/neodysk/issues/2099)) ([#412](https://github.com/DemianosHB/neodysk/issues/412)) ([4c10a82](https://github.com/DemianosHB/neodysk/commit/4c10a82ed96032195f6099e8100a0aa3bb3d4238))
* **deps:** port upstream minimatch bump to 11.0.10 in /ui ([#2100](https://github.com/DemianosHB/neodysk/issues/2100)) ([#413](https://github.com/DemianosHB/neodysk/issues/413)) ([c2bf465](https://github.com/DemianosHB/neodysk/commit/c2bf46578149067f29f0d7a11236790af0515e7a))
* **deps:** port upstream npm-minor-patch group in /ui with 4 updates ([#2111](https://github.com/DemianosHB/neodysk/issues/2111)) ([#414](https://github.com/DemianosHB/neodysk/issues/414)) ([0b21e9b](https://github.com/DemianosHB/neodysk/commit/0b21e9ba1bfb3cf8f77cdd5e30a3fe7e68eee7b9))
* **docker:** copy vendored crates before cargo chef cook (upstream [#2103](https://github.com/DemianosHB/neodysk/issues/2103)) ([1d3a07d](https://github.com/DemianosHB/neodysk/commit/1d3a07d545bf725b67d20597000a970e0f1c1a81))
* **docker:** port upstream image build fix — vendored crates are copied before cargo chef cook ([#2103](https://github.com/DemianosHB/neodysk/issues/2103)) ([#410](https://github.com/DemianosHB/neodysk/issues/410)) ([1d3a07d](https://github.com/DemianosHB/neodysk/commit/1d3a07d545bf725b67d20597000a970e0f1c1a81))
* **nntp:** port upstream login-rejection pause and retry ([#2080](https://github.com/DemianosHB/neodysk/issues/2080)) ([#376](https://github.com/DemianosHB/neodysk/issues/376)) ([48c5202](https://github.com/DemianosHB/neodysk/commit/48c5202f33677049c4689d6e716f93be151a97f8))
* **nntp:** port upstream wrong-article fix ([#2079](https://github.com/DemianosHB/neodysk/issues/2079)) ([#375](https://github.com/DemianosHB/neodysk/issues/375)) ([2dcf046](https://github.com/DemianosHB/neodysk/commit/2dcf046bfb8ba24ec695d01b4705e79a5e02f727))
* **play:** direct-play stall failover re-arms after each swap; play watch tasks end with the play budget ([#395](https://github.com/DemianosHB/neodysk/issues/395)) ([7559d54](https://github.com/DemianosHB/neodysk/commit/7559d549fccfc152be107a062905efbb0493cc3a))
* **play:** re-arm the stall failover across swaps and bound all play watch tasks by the budget ([#382](https://github.com/DemianosHB/neodysk/issues/382), [#383](https://github.com/DemianosHB/neodysk/issues/383)) ([7559d54](https://github.com/DemianosHB/neodysk/commit/7559d549fccfc152be107a062905efbb0493cc3a))
* **queue:** port upstream duplicate-article import fix — an NZB listing one article twice no longer imports as complete ([#2093](https://github.com/DemianosHB/neodysk/issues/2093)) ([#411](https://github.com/DemianosHB/neodysk/issues/411)) ([71a9a00](https://github.com/DemianosHB/neodysk/commit/71a9a00f71d40a1dba784ddd978b7d981af1d75f))
* **queue:** port upstream renamed RAR volume fix ([#2084](https://github.com/DemianosHB/neodysk/issues/2084)) ([#373](https://github.com/DemianosHB/neodysk/issues/373)) ([f6c8586](https://github.com/DemianosHB/neodysk/commit/f6c85864e41ad52ab88cee5ba9c6d12a2e6027c3))
* **release-notes:** drop plain-language notes that start with N/A ([#389](https://github.com/DemianosHB/neodysk/issues/389)) ([ace1098](https://github.com/DemianosHB/neodysk/commit/ace109882d977231eae5c5cba8ccc7890b7a34f8))
* **sab:** port upstream nested playback files and unread cleanup in shared categories ([#2094](https://github.com/DemianosHB/neodysk/issues/2094)) ([#420](https://github.com/DemianosHB/neodysk/issues/420)) ([899e3e9](https://github.com/DemianosHB/neodysk/commit/899e3e9525e00d18be35a45058e26687a375d1a0))
* **sab:** support nested playback files and unread cleanup in shared categories (upstream [#2094](https://github.com/DemianosHB/neodysk/issues/2094)) ([899e3e9](https://github.com/DemianosHB/neodysk/commit/899e3e9525e00d18be35a45058e26687a375d1a0))
* **ui:** counts of 1,000 and more show digit grouping on every page (upstream [#2101](https://github.com/DemianosHB/neodysk/issues/2101)) ([d0bf233](https://github.com/DemianosHB/neodysk/commit/d0bf233d319c9df90471a623c0afbb22605b6e52))
* **ui:** port upstream amber warning icons and phone layout fixes ([#2081](https://github.com/DemianosHB/neodysk/issues/2081)) ([#379](https://github.com/DemianosHB/neodysk/issues/379)) ([ceae28c](https://github.com/DemianosHB/neodysk/commit/ceae28cc93711bc7dcd74464f09bae2d8f61dd43))
* **ui:** port upstream digit grouping for counts of 1,000 and more on every page ([#2101](https://github.com/DemianosHB/neodysk/issues/2101)) ([#415](https://github.com/DemianosHB/neodysk/issues/415)) ([d0bf233](https://github.com/DemianosHB/neodysk/commit/d0bf233d319c9df90471a623c0afbb22605b6e52))
* **ui:** port upstream Explorer plural fix — "1 file in 1 folder" instead of "1 folders" ([#2110](https://github.com/DemianosHB/neodysk/issues/2110)) ([#418](https://github.com/DemianosHB/neodysk/issues/418)) ([68b4f3e](https://github.com/DemianosHB/neodysk/commit/68b4f3ef012a92e2dbd3d43be64b3c7f505328ec))
* **ui:** port upstream Health page action count, pager and live updates ([#2095](https://github.com/DemianosHB/neodysk/issues/2095)) ([#419](https://github.com/DemianosHB/neodysk/issues/419)) ([4694baa](https://github.com/DemianosHB/neodysk/commit/4694baad3f4670ab16c48b4bb61d3998f3bb5707))
* **ui:** stop settings/maintenance reading an unread settings object the API does not send ([d8da1cc](https://github.com/DemianosHB/neodysk/commit/d8da1cc4d83967b536b3453cfbfe91d089c9ef62))
* **ui:** the maintenance settings page no longer fails to load ([#396](https://github.com/DemianosHB/neodysk/issues/396)) ([d8da1cc](https://github.com/DemianosHB/neodysk/commit/d8da1cc4d83967b536b3453cfbfe91d089c9ef62))

## [2.2.0](https://github.com/DemianosHB/neodysk/compare/v2.1.0...v2.2.0) (2026-12-05)


### Features

* **health:** stop repeated automatic replacements of the same episode or movie, and show whether a replacement passed its health check ([#359](https://github.com/DemianosHB/neodysk/issues/359)) ([536d238](https://github.com/DemianosHB/neodysk/commit/536d2385a45ad6b4c4871257e71d3ce14b2f76a3))
* **play:** direct play starts pre-healed on releases with wrong NZB segment sizes ([#362](https://github.com/DemianosHB/neodysk/issues/362)) ([a353c8a](https://github.com/DemianosHB/neodysk/commit/a353c8afcecdff71b220f32a5eb58370c1177577))
* **queue:** port upstream remove-unread-downloads maintenance job ([#355](https://github.com/DemianosHB/neodysk/issues/355)) ([664ac6d](https://github.com/DemianosHB/neodysk/commit/664ac6d268576610b9fefbc2d0805f048df22b68))
* **queue:** stored RAR volumes inside an encrypted 7z now import as one playable video ([#351](https://github.com/DemianosHB/neodysk/issues/351)) ([1f407da](https://github.com/DemianosHB/neodysk/commit/1f407dab1d8ab661169a5ace6602634415312c95))


### Bug Fixes

* **arr:** judge a season pack at the end of a long Arr queue on all its episodes ([#348](https://github.com/DemianosHB/neodysk/issues/348)) ([d6f8c3e](https://github.com/DemianosHB/neodysk/commit/d6f8c3ed42b38c6c50847987fff360962f223da5))
* **arr:** port upstream season-pack judgment at the end of long Arr queues ([#2032](https://github.com/DemianosHB/neodysk/issues/2032), neodysk [#335](https://github.com/DemianosHB/neodysk/issues/335)) ([d6f8c3e](https://github.com/DemianosHB/neodysk/commit/d6f8c3ed42b38c6c50847987fff360962f223da5))
* **db:** keep PostgreSQL passwords out of error messages and logs ([#352](https://github.com/DemianosHB/neodysk/issues/352)) ([92ed449](https://github.com/DemianosHB/neodysk/commit/92ed44966b5ca1bd8bee1e91747fecf21f070cb9))
* **deps:** bump encoding_rs to 0.8.44 (upstream [#2052](https://github.com/DemianosHB/neodysk/issues/2052)) ([#346](https://github.com/DemianosHB/neodysk/issues/346)) ([cded1d9](https://github.com/DemianosHB/neodysk/commit/cded1d95a1dff583571a663a6de3e81b1bb7a3d6))
* **deps:** port upstream encoding_rs bump to 0.8.44 ([#2052](https://github.com/DemianosHB/neodysk/issues/2052), neodysk [#340](https://github.com/DemianosHB/neodysk/issues/340)) ([cded1d9](https://github.com/DemianosHB/neodysk/commit/cded1d95a1dff583571a663a6de3e81b1bb7a3d6))
* **import:** a hung library mount no longer stops Arrs from adding downloads ([#354](https://github.com/DemianosHB/neodysk/issues/354)) ([8d6f7aa](https://github.com/DemianosHB/neodysk/commit/8d6f7aa0a774e750fcb5668601f2d2c58997c0c3))
* **providers:** tune skips unsupported ports and warns before applying plain connections ([#334](https://github.com/DemianosHB/neodysk/issues/334)) ([a413f7a](https://github.com/DemianosHB/neodysk/commit/a413f7a0863511d4db204937e58ef40f217f0351))
* **stream:** play valid articles whose yEnc length does not match the announced size ([#347](https://github.com/DemianosHB/neodysk/issues/347)) ([e331a1c](https://github.com/DemianosHB/neodysk/commit/e331a1c502e641d0131fc83f32fc86ff2f9f9711))
* **stream:** port upstream yEnc placement validation using decoded length ([#2057](https://github.com/DemianosHB/neodysk/issues/2057), neodysk [#338](https://github.com/DemianosHB/neodysk/issues/338)) ([e331a1c](https://github.com/DemianosHB/neodysk/commit/e331a1c502e641d0131fc83f32fc86ff2f9f9711))
* **ui:** port upstream provider speed tests reporting the full delivered speed ([#2063](https://github.com/DemianosHB/neodysk/issues/2063), neodysk [#342](https://github.com/DemianosHB/neodysk/issues/342)) ([81574fb](https://github.com/DemianosHB/neodysk/commit/81574fb952e9dc186169832b3802a51768d91db5))
* **ui:** provider speed tests report the full speed the provider delivered ([#349](https://github.com/DemianosHB/neodysk/issues/349)) ([81574fb](https://github.com/DemianosHB/neodysk/commit/81574fb952e9dc186169832b3802a51768d91db5))

## [2.1.0](https://github.com/DemianosHB/neodysk/compare/v2.0.5...v2.1.0) (2026-12-04)


### Features

* **api:** coalesce followers of a direct-streamed play link onto the leader's winner ([7a84b12](https://github.com/DemianosHB/neodysk/commit/7a84b127ab8206271612767bdbfd8d2ddb9bfa02))
* **api:** count direct play streams as their own delivery kind ([6a738a1](https://github.com/DemianosHB/neodysk/commit/6a738a1f08681f57fc810b06e0bfb64045e8b93f))
* **api:** direct play streams show up as their own delivery kind in reads and stats ([#310](https://github.com/DemianosHB/neodysk/issues/310)) ([6a738a1](https://github.com/DemianosHB/neodysk/commit/6a738a1f08681f57fc810b06e0bfb64045e8b93f))
* **api:** double-clicks on a play link no longer re-run the whole candidate verification ([#308](https://github.com/DemianosHB/neodysk/issues/308)) ([7a84b12](https://github.com/DemianosHB/neodysk/commit/7a84b127ab8206271612767bdbfd8d2ddb9bfa02))
* **api:** watchtower lists with tvdb/tmdb/mal/anilist ids now expand and resolve like IMDb ids ([#313](https://github.com/DemianosHB/neodysk/issues/313)) ([f16461b](https://github.com/DemianosHB/neodysk/commit/f16461bf7352dcd1a49b534f52e61b9a5ea3c05a))
* **api:** watchtower resolves non-IMDb content ids via Wikidata before episode enumeration ([#80](https://github.com/DemianosHB/neodysk/issues/80)) ([f16461b](https://github.com/DemianosHB/neodysk/commit/f16461bf7352dcd1a49b534f52e61b9a5ea3c05a))
* **providers:** pause background work during tests and add per-provider "Tune connections" ([#319](https://github.com/DemianosHB/neodysk/issues/319)) ([a105cf0](https://github.com/DemianosHB/neodysk/commit/a105cf0375ada0133247b7dd75fab48ff65360a4))
* **providers:** wire the benchmark gate and add per-provider connection tuning ([a105cf0](https://github.com/DemianosHB/neodysk/commit/a105cf0375ada0133247b7dd75fab48ff65360a4))
* **ui:** port upstream Explorer row-menu delete [#2014](https://github.com/DemianosHB/neodysk/issues/2014) ([#287](https://github.com/DemianosHB/neodysk/issues/287)) ([7ee978c](https://github.com/DemianosHB/neodysk/commit/7ee978c5c58716787b0885a33a0fb11dbc566efe))


### Bug Fixes

* **api:** answer a retryable 503 when the direct-play first chunk hits EOF ([fff45c1](https://github.com/DemianosHB/neodysk/commit/fff45c182215cc01b534b977c63d4fa19327a592))
* **api:** archive inspection in direct play now respects the remaining play budget ([#306](https://github.com/DemianosHB/neodysk/issues/306)) ([d4e0c3c](https://github.com/DemianosHB/neodysk/commit/d4e0c3cf7876c74738809a2a3a06af1ad9d95d9c))
* **api:** bound the direct-play archive inspect cap by the remaining play budget ([d4e0c3c](https://github.com/DemianosHB/neodysk/commit/d4e0c3cf7876c74738809a2a3a06af1ad9d95d9c))
* **api:** direct play falls back to queueing when the head read fails and watchdog is off ([#302](https://github.com/DemianosHB/neodysk/issues/302)) ([9809aa8](https://github.com/DemianosHB/neodysk/commit/9809aa80e24895d1437e742c209a4ed8ac031efa))
* **api:** direct play no longer sends a zero-filled first chunk on an unservable head ([#301](https://github.com/DemianosHB/neodysk/issues/301)) ([fff45c1](https://github.com/DemianosHB/neodysk/commit/fff45c182215cc01b534b977c63d4fa19327a592))
* **api:** direct-play stall watcher ends with the play budget instead of running forever ([#305](https://github.com/DemianosHB/neodysk/issues/305)) ([b800032](https://github.com/DemianosHB/neodysk/commit/b8000327076b1fd45d3a467f86e03e74f58ffbf7))
* **api:** end the direct-stream stall watch when the play budget elapses ([b800032](https://github.com/DemianosHB/neodysk/commit/b8000327076b1fd45d3a467f86e03e74f58ffbf7))
* **api:** failover item state no longer accumulates for ended reads ([#303](https://github.com/DemianosHB/neodysk/issues/303)) ([f662910](https://github.com/DemianosHB/neodysk/commit/f6629106444545c159a5c4fa3354d1d299dbc01d))
* **api:** fall back to the queue commit when the direct-play head read fails in the watchdog-off flow ([9809aa8](https://github.com/DemianosHB/neodysk/commit/9809aa80e24895d1437e742c209a4ed8ac031efa))
* **api:** port upstream support-bundle API-key leak fix [#2003](https://github.com/DemianosHB/neodysk/issues/2003) ([#283](https://github.com/DemianosHB/neodysk/issues/283)) ([d9487c6](https://github.com/DemianosHB/neodysk/commit/d9487c655844b867a7636b6928ea4a010d6eedbe))
* **api:** validate warden import bodies against CodeQL unsafe-deserialization ([6cb9f76](https://github.com/DemianosHB/neodysk/commit/6cb9f76387a776a9b887dea78701b1302178f93b))
* **api:** warden imports now reject wrong versions and invalid source entries ([#311](https://github.com/DemianosHB/neodysk/issues/311)) ([6cb9f76](https://github.com/DemianosHB/neodysk/commit/6cb9f76387a776a9b887dea78701b1302178f93b))
* **arr:** port upstream queue-length reporting fix [#2031](https://github.com/DemianosHB/neodysk/issues/2031) ([#300](https://github.com/DemianosHB/neodysk/issues/300)) ([1b3b947](https://github.com/DemianosHB/neodysk/commit/1b3b94780d9a09bb0c10beeebd930b8460abda90))
* **db:** port upstream PostgreSQL unlinked-delete lock fix [#2017](https://github.com/DemianosHB/neodysk/issues/2017) ([#288](https://github.com/DemianosHB/neodysk/issues/288)) ([0c9fa29](https://github.com/DemianosHB/neodysk/commit/0c9fa291a3d94416165b399b4fa13147d3d19502))
* **import:** port upstream 1.x upgrade link-loss fix [#2011](https://github.com/DemianosHB/neodysk/issues/2011) ([#286](https://github.com/DemianosHB/neodysk/issues/286)) ([320e2e4](https://github.com/DemianosHB/neodysk/commit/320e2e4875901ce969318663399689c9c8efa698))
* **maintenance:** port upstream dead-link review fix [#2048](https://github.com/DemianosHB/neodysk/issues/2048) ([#289](https://github.com/DemianosHB/neodysk/issues/289)) ([29d03c6](https://github.com/DemianosHB/neodysk/commit/29d03c60797c735f0c83a0551ca7897751793e8c))
* **maintenance:** port upstream remove-unlinked-files two-run grace fixes [#2015](https://github.com/DemianosHB/neodysk/issues/2015), [#2016](https://github.com/DemianosHB/neodysk/issues/2016) ([#284](https://github.com/DemianosHB/neodysk/issues/284)) ([7a36715](https://github.com/DemianosHB/neodysk/commit/7a3671551ebeccf76a78b88cc4dd29f084367459))
* **sab:** port upstream addurl NZB-name fix [#2028](https://github.com/DemianosHB/neodysk/issues/2028) ([#299](https://github.com/DemianosHB/neodysk/issues/299)) ([335a63e](https://github.com/DemianosHB/neodysk/commit/335a63e081d8ffcb01bbc6639cc1eb60e427a555))


### Performance Improvements

* **api:** direct-play archive inspection no longer queues behind background work ([#304](https://github.com/DemianosHB/neodysk/issues/304)) ([8308d4b](https://github.com/DemianosHB/neodysk/commit/8308d4be7194208ddc150afa9c34729441063edf))
* **api:** run the direct-play archive inspection as stream work ([8308d4b](https://github.com/DemianosHB/neodysk/commit/8308d4be7194208ddc150afa9c34729441063edf))


### Documentation

* add Roadmap wiki page with the prioritized community feature wishlist (issues [#314](https://github.com/DemianosHB/neodysk/issues/314)-[#329](https://github.com/DemianosHB/neodysk/issues/329)) ([#330](https://github.com/DemianosHB/neodysk/issues/330)) ([05c6446](https://github.com/DemianosHB/neodysk/commit/05c64468c3223d15824e7a2f367a187ce934921a))
* mark the 1.x line as archived (v1-archive tag) ([#271](https://github.com/DemianosHB/neodysk/issues/271)) ([85f1d4d](https://github.com/DemianosHB/neodysk/commit/85f1d4d8b65aff1a4f6ac31d70d7321f6863991c))
* **workflows:** fix stale v1-branch references in workflow comments ([#309](https://github.com/DemianosHB/neodysk/issues/309)) ([9f2427e](https://github.com/DemianosHB/neodysk/commit/9f2427e8927a65936c6f0262adb2aeed9f93684d))

## [2.0.5](https://github.com/DemianosHB/neodysk/compare/v2.0.4...v2.0.5) (2026-12-03)


### Features

* **auth:** roles plus a dedicated read-only WebDAV credential ([#254](https://github.com/DemianosHB/neodysk/issues/254)) ([891a289](https://github.com/DemianosHB/neodysk/commit/891a289ba9f50b61d5b5c26a5def92f45d60c5bb))
* **backup:** automated backup and restore for PostgreSQL ([#255](https://github.com/DemianosHB/neodysk/issues/255)) ([1f1a0d0](https://github.com/DemianosHB/neodysk/commit/1f1a0d04b658b4e39a3ab81126af38922806df61))


### Bug Fixes

* **deps:** update infinidysk-fuse to 0.12.0 (upstream [#2020](https://github.com/DemianosHB/neodysk/issues/2020)) ([#246](https://github.com/DemianosHB/neodysk/issues/246)) ([3c17212](https://github.com/DemianosHB/neodysk/commit/3c172121c6def7f886856c74d54579fcdd947e7e))
* **health:** port upstream repair-blocklist and playback-damage fixes [#2007](https://github.com/DemianosHB/neodysk/issues/2007), [#2023](https://github.com/DemianosHB/neodysk/issues/2023) ([#248](https://github.com/DemianosHB/neodysk/issues/248)) ([ee80034](https://github.com/DemianosHB/neodysk/commit/ee80034f2e1ecbf63253e74a31f508f34bc60ae0))
* **health:** retry saving playback holes from a fresh read ([#261](https://github.com/DemianosHB/neodysk/issues/261)) ([d99b423](https://github.com/DemianosHB/neodysk/commit/d99b4238275ffee3b664f4c30339cbb6b1f67b47))
* **mount:** port upstream container-warning and background-request fixes [#2027](https://github.com/DemianosHB/neodysk/issues/2027), [#2030](https://github.com/DemianosHB/neodysk/issues/2030) ([#250](https://github.com/DemianosHB/neodysk/issues/250)) ([4103418](https://github.com/DemianosHB/neodysk/commit/4103418a169e7e39ddc46f0e8201b5d54bf964b1))
* **queue:** document the whole-body read at import as the accepted ceiling ([#267](https://github.com/DemianosHB/neodysk/issues/267)) ([03d2d32](https://github.com/DemianosHB/neodysk/commit/03d2d328703ba792c386489322ff8a1898fb00eb))
* **queue:** port upstream NZB import and stall-detector fixes [#2025](https://github.com/DemianosHB/neodysk/issues/2025), [#2024](https://github.com/DemianosHB/neodysk/issues/2024), [#2009](https://github.com/DemianosHB/neodysk/issues/2009) ([#247](https://github.com/DemianosHB/neodysk/issues/247)) ([92fc99e](https://github.com/DemianosHB/neodysk/commit/92fc99eac4d752071110c8a764c51e1dd4056dd0))
* **rust:** accept the legacy STRM use-count loss window as the ceiling ([#260](https://github.com/DemianosHB/neodysk/issues/260)) ([50c9173](https://github.com/DemianosHB/neodysk/commit/50c9173eeaf8c163c9cd9f180401a6e40c9e7916))
* **rust:** close the remaining [#96](https://github.com/DemianosHB/neodysk/issues/96) ponytail markers in eight pieces ([#257](https://github.com/DemianosHB/neodysk/issues/257)) ([0cc9dd9](https://github.com/DemianosHB/neodysk/commit/0cc9dd9fad94e890dc2c1bb54f0adc07873c5eae))
* **rust:** drop the one-shot handoff-jobs migration at start-up ([#259](https://github.com/DemianosHB/neodysk/issues/259)) ([053f1ce](https://github.com/DemianosHB/neodysk/commit/053f1ce36504cd6f9ce77fc10c89feff5f3abee4))
* **stream:** bound replacements waiting for a busy disk writer ([#258](https://github.com/DemianosHB/neodysk/issues/258)) ([139297f](https://github.com/DemianosHB/neodysk/commit/139297fdc8cccf0d12abc6cad1753a3605d77e71))
* **stream:** document the two accepted streaming ceilings ([#263](https://github.com/DemianosHB/neodysk/issues/263)) ([357cbfe](https://github.com/DemianosHB/neodysk/commit/357cbfef18454455c6e2b2dbff8d16dea8aa2de3))
* **stream:** resuming playback on a not-yet-healed file serves the posted bytes from the resume point ([#253](https://github.com/DemianosHB/neodysk/issues/253)) ([f8f41a2](https://github.com/DemianosHB/neodysk/commit/f8f41a2a823ff00df77617158ebedc2dd2c0bc47))
* **vfs:** store deleted completed links in the database ([#264](https://github.com/DemianosHB/neodysk/issues/264)) ([ebf309a](https://github.com/DemianosHB/neodysk/commit/ebf309acd613c85df7d775e844c037e70fe0c124))
* **webdav:** links an Arr deleted from completed downloads no longer come back during a long import (upstream [#2008](https://github.com/DemianosHB/neodysk/issues/2008)) ([#249](https://github.com/DemianosHB/neodysk/issues/249)) ([91da1ac](https://github.com/DemianosHB/neodysk/commit/91da1ac23bacd82ad9366cdb686bc5f5bf23fb32))


### Performance Improvements

* lower CPU per streamed MB at high connection counts ([#256](https://github.com/DemianosHB/neodysk/issues/256)) ([f18f5f0](https://github.com/DemianosHB/neodysk/commit/f18f5f0aea84ec650abe7a8de365e9a162ef519b))
* **nntp:** shard hot-path locks and reuse read buffers in the delivery hot path ([f18f5f0](https://github.com/DemianosHB/neodysk/commit/f18f5f0aea84ec650abe7a8de365e9a162ef519b))


### Documentation

* **arr:** record the Sportarr API facts behind the missing repair shape ([#268](https://github.com/DemianosHB/neodysk/issues/268)) ([45bf309](https://github.com/DemianosHB/neodysk/commit/45bf3097255d6360643faa3200123a5a7edf4a76))
* **readme:** list the Connect-Arr-Apps and Stremio-Addons wiki pages ([#262](https://github.com/DemianosHB/neodysk/issues/262)) ([804b69b](https://github.com/DemianosHB/neodysk/commit/804b69b0e09fb670f368a073aff6c3c13f8fb3bf))

## [2.0.4](https://github.com/DemianosHB/neodysk/compare/v2.0.3...v2.0.4) (2026-12-03)


### Features

* **archive:** stream packed RAR members via unrar-rs ([#190](https://github.com/DemianosHB/neodysk/issues/190), part 3) ([#235](https://github.com/DemianosHB/neodysk/issues/235)) ([55e5591](https://github.com/DemianosHB/neodysk/commit/55e5591452dae264175b2ad543a46585ae0cc590))
* **archive:** stream ZIP releases with stored or deflate-compressed members directly ([#232](https://github.com/DemianosHB/neodysk/issues/232)) ([d75ff66](https://github.com/DemianosHB/neodysk/commit/d75ff6661eca785534b07de044d3e697d01a71a4))
* **play:** stream archive-packed releases directly when header inspection fits the play budget ([#229](https://github.com/DemianosHB/neodysk/issues/229)) ([808e9eb](https://github.com/DemianosHB/neodysk/commit/808e9eb0a0b05f8f7efb031418585ee2b3895459))


### Bug Fixes

* **stream:** heal an untrusted layout from a provider quorum's posted geometry ([#234](https://github.com/DemianosHB/neodysk/issues/234)) ([dbd1aa3](https://github.com/DemianosHB/neodysk/commit/dbd1aa3f52e00742ff88834c60590e3bc28a2ac1))
* **ui:** make "Add webhook" work on plain-HTTP LAN addresses ([#231](https://github.com/DemianosHB/neodysk/issues/231)) ([4cce05d](https://github.com/DemianosHB/neodysk/commit/4cce05d36330f8254e4eb84d88dfaf6bf7166360))

## [2.0.3](https://github.com/DemianosHB/neodysk/compare/v2.0.2...v2.0.3) (2026-12-02)


### Features

* **health:** manual library-wide availability scan ([241efa7](https://github.com/DemianosHB/neodysk/commit/241efa784744a7fb99b22283b4764b579316c3c9)), closes [#67](https://github.com/DemianosHB/neodysk/issues/67)
* **health:** manual library-wide availability scan from the Health page ([d39570f](https://github.com/DemianosHB/neodysk/commit/d39570f51872f33a8c790aeb53f71c2cdade938e))
* **network:** global bandwidth limit and global connection cap ([702fb70](https://github.com/DemianosHB/neodysk/commit/702fb7006337a27ae3621510c33653cbd7e719ea))
* **network:** global bandwidth limit and global connection cap ([90a268b](https://github.com/DemianosHB/neodysk/commit/90a268b85c73485e9aa9383008fda176585e581f))
* **notifications:** outbound webhooks (generic/Gotify/ntfy) for health, repair, watchtower and import events ([989fbd1](https://github.com/DemianosHB/neodysk/commit/989fbd193819e31c5ee3d8c13fd7d6b6d95ccdaa))
* **notifications:** user notifications via webhooks, Gotify and ntfy for health, repair, watchtower and import events ([2602656](https://github.com/DemianosHB/neodysk/commit/2602656be2881be2042eb526e74da1078ab01328))
* **proxy:** route NZB fetch through the outbound SOCKS5 proxy ([2f9b271](https://github.com/DemianosHB/neodysk/commit/2f9b2712c84e18b33d9da899ab87f0e378b9e5b0)), closes [#64](https://github.com/DemianosHB/neodysk/issues/64)


### Bug Fixes

* **db:** fold names in Rust for searches and sibling-name checks ([cfde02b](https://github.com/DemianosHB/neodysk/commit/cfde02b7e443f21cf881ac5a71a0020776f5b82f))
* **db:** fold names in Rust for searches and sibling-name checks (upstream [#2010](https://github.com/DemianosHB/neodysk/issues/2010)) ([d841fd4](https://github.com/DemianosHB/neodysk/commit/d841fd48ab375c1ead090279a7e28ec84425e416))
* **db:** renumber folded-names migration to 0023 (0022 taken by notification_deliveries) ([#223](https://github.com/DemianosHB/neodysk/issues/223)) ([fb18b3c](https://github.com/DemianosHB/neodysk/commit/fb18b3c5fd2372b8b8227561cedab57da58750cf))
* **deps:** bump ipnet to 2.12.3 ([dc3b0af](https://github.com/DemianosHB/neodysk/commit/dc3b0afad6687fede9df04b172dd6f658c576648))
* **deps:** bump ipnet to 2.12.3 (upstream [#2041](https://github.com/DemianosHB/neodysk/issues/2041)) ([3332e5e](https://github.com/DemianosHB/neodysk/commit/3332e5e6f7639f3d23ad71dff5eac7045d4e163b))
* **deps:** bump lucide-react to 1.84.0 in ui ([bcffdc7](https://github.com/DemianosHB/neodysk/commit/bcffdc7de6a85280b5043250b877e473ab1b90bc))
* **deps:** bump lucide-react to 1.84.0 in ui (upstream [#2039](https://github.com/DemianosHB/neodysk/issues/2039)) ([af8f0f4](https://github.com/DemianosHB/neodysk/commit/af8f0f4107b2aeb7476814e5f317c2919be61c80))
* **health:** check suspect files before new imports once confirmation is due ([ce14299](https://github.com/DemianosHB/neodysk/commit/ce1429901b28cb9943bf05a6aa09fdf4624b00e3))
* **health:** check suspect files before new imports once confirmation is due (upstream [#2012](https://github.com/DemianosHB/neodysk/issues/2012)) ([d4f845a](https://github.com/DemianosHB/neodysk/commit/d4f845a9db0894c07a7ee26d3fc56a82d0496fef))
* honor sab queue sort/dir and align retention expiry with hourly discovery ([a6a960c](https://github.com/DemianosHB/neodysk/commit/a6a960c92196c2d7dc09e59ee1aa6f46e65efb51))
* **import:** STRM files carried over from 1.x are cleaned up with their download history ([8654235](https://github.com/DemianosHB/neodysk/commit/8654235be7a7513ac6e38f2ac5026e501cc29230))
* **import:** STRM files carried over from 1.x are cleaned up with their download history (upstream [#2004](https://github.com/DemianosHB/neodysk/issues/2004)) ([33a836f](https://github.com/DemianosHB/neodysk/commit/33a836f2f87eec0f13917013246ebc3debfb2529))
* **queue:** deleting a job that is downloading stops it right away ([6c0cf95](https://github.com/DemianosHB/neodysk/commit/6c0cf9533b974e39d2f0f58cd39ba0bd372189e0))
* **queue:** deleting a job that is downloading stops it right away (upstream [#2005](https://github.com/DemianosHB/neodysk/issues/2005)) ([f973f7b](https://github.com/DemianosHB/neodysk/commit/f973f7be6a7253c3f5133deede187f78f50b8a99))
* **security:** add .gitleaks.toml allowlist for test fixtures ([9837406](https://github.com/DemianosHB/neodysk/commit/98374064ffeeb6af3e1357fbe4cca8c0c9278767))
* **security:** add .gitleaks.toml allowlist for test fixtures ([a9a1d18](https://github.com/DemianosHB/neodysk/commit/a9a1d184fb08937b97440871261202fb6cf579f4))
* **ui:** keep Explorer file details readable on narrow screens ([1ed9d4a](https://github.com/DemianosHB/neodysk/commit/1ed9d4a8c1731d1c0ae675dbb597ef80a60cbfc5))
* **ui:** keep Explorer file details readable on narrow screens (upstream [#2013](https://github.com/DemianosHB/neodysk/issues/2013)) ([ca57006](https://github.com/DemianosHB/neodysk/commit/ca57006b2f352c32131b8043b7a2f780f96fd281))
* **webdav:** a restart no longer loses the count of STRM files still using the 1.x link form ([3ca4b19](https://github.com/DemianosHB/neodysk/commit/3ca4b1999cb2e12c045a63a5ec642a991372512a))
* **webdav:** a restart no longer loses the count of STRM files still using the 1.x link form (upstream [#2006](https://github.com/DemianosHB/neodysk/issues/2006)) ([6583d54](https://github.com/DemianosHB/neodysk/commit/6583d54c48af38d1a40df6e283f3e6936ca8356e))


### Performance Improvements

* **nntp:** drop per-request heap allocations in the streaming hot path ([f0d0d14](https://github.com/DemianosHB/neodysk/commit/f0d0d14d4f97cb9df9790b2dedade064e52453cc))
* **nntp:** drop per-request heap allocations in the streaming hot path ([c82c28a](https://github.com/DemianosHB/neodysk/commit/c82c28a027b02098ed41d8c733f42cd5caf8b17e)), closes [#144](https://github.com/DemianosHB/neodysk/issues/144)
* **stream:** serve streamed partial segment bodies with fewer copies ([3afedd2](https://github.com/DemianosHB/neodysk/commit/3afedd2921b76f3bfbf7745c2b4123b5a47d0358))
* **stream:** serve streamed partial segment bodies with fewer copies ([47b3f63](https://github.com/DemianosHB/neodysk/commit/47b3f63f12e458e30b4ddfbfaa6d7e4920db4144)), closes [#146](https://github.com/DemianosHB/neodysk/issues/146)
* **stream:** stop re-sorting latency samples on every hedge poll ([26148dc](https://github.com/DemianosHB/neodysk/commit/26148dc934615bf29acd2879b554de330dcf41c6))
* **stream:** stop re-sorting latency samples on every hedge poll ([65846cc](https://github.com/DemianosHB/neodysk/commit/65846ccefc182e9b25482de77ca3d3f68adf4455)), closes [#147](https://github.com/DemianosHB/neodysk/issues/147)

## [2.0.2](https://github.com/DemianosHB/neodysk/compare/v2.0.1...v2.0.2) (2026-12-01)


### Features

* **vfs:** make the decoded-metadata cache size a performance setting ([f0ffedf](https://github.com/DemianosHB/neodysk/commit/f0ffedfeecd208015dad87a578447581a8328d62))


### Bug Fixes

* **arr:** cache the probed API version per instance and page larger queues further ([bd85faa](https://github.com/DemianosHB/neodysk/commit/bd85faaa5db77338ec8bdc63ac8cbef6a723a3c0))
* **arr:** fewer API probes per operation and full reads of large Arr queues ([8a6713b](https://github.com/DemianosHB/neodysk/commit/8a6713bdca6cb1844f0aaf6306bf3e1167c5adf1))
* **ci:** bump rust/version.txt via version-file, not extra-files ([7beaa33](https://github.com/DemianosHB/neodysk/commit/7beaa338bda4deadfbecbb53990ab39536b4a0d3))
* **ci:** bump rust/version.txt via version-file, not extra-files ([b734636](https://github.com/DemianosHB/neodysk/commit/b7346366a76d3099e976c452c9adda5f458e1324))
* **ci:** point release-please at the dotted .release-please-config.json ([cfc36d6](https://github.com/DemianosHB/neodysk/commit/cfc36d69b42c670d254facf8d7e32149f002e31f))
* **ci:** point release-please at the dotted .release-please-config.json ([c104de4](https://github.com/DemianosHB/neodysk/commit/c104de44f1a7e2a738a7dc87151666e9383c2973))
* **ci:** read issue number from gh issue create URL output ([4213c14](https://github.com/DemianosHB/neodysk/commit/4213c147a4e4418de8f1fb09d411661dcd04b65e))
* **ci:** read issue number from gh issue create URL output ([6b5b274](https://github.com/DemianosHB/neodysk/commit/6b5b27419d57138cb9bd7e94b9eeeea14fb26d3e))
* **ci:** run release-please-action v5 in its default manifest mode ([0a307e8](https://github.com/DemianosHB/neodysk/commit/0a307e80956524823b449ddad22951c8daf54877))
* **ci:** run release-please-action v5 in its default manifest mode ([8ec7fee](https://github.com/DemianosHB/neodysk/commit/8ec7fee46c6eb8d592548302cbeb6a09c633d3ab))
* **db:** batch history lookups and find never-checked files through the health index ([08e602d](https://github.com/DemianosHB/neodysk/commit/08e602d85159f80c976c92bb10cc52d14f74b4e9))
* **db:** close the remaining ponytail gaps tracked in [#91](https://github.com/DemianosHB/neodysk/issues/91) ([2b248f2](https://github.com/DemianosHB/neodysk/commit/2b248f20b49a3c31a307230a760996bcf2867bfc))
* **db:** lock search reservations per media with an advisory lock on PostgreSQL ([a741d8e](https://github.com/DemianosHB/neodysk/commit/a741d8e5845cc2cded3bbe9aa798de6a45ea6506))
* **deps:** bump the cargo-minor-patch group with 8 updates (upstream [#1978](https://github.com/DemianosHB/neodysk/issues/1978)) ([01d9806](https://github.com/DemianosHB/neodysk/commit/01d98068852b7181d13c1bdb638b3b2e48fe53bc))
* **deps:** bump the cargo-minor-patch group with 8 updates (upstream [#1978](https://github.com/DemianosHB/neodysk/issues/1978)) ([e7ad924](https://github.com/DemianosHB/neodysk/commit/e7ad924f4e88181d841742093a8a8a5d37c7ae5e))
* **deps:** update curve25519-dalek to 5.1.0 and sha2 to 0.11.3 ([786a209](https://github.com/DemianosHB/neodysk/commit/786a2094ac5e94cd8473fdc8031632212cc1ebc5)), closes [#165](https://github.com/DemianosHB/neodysk/issues/165)
* **health:** keep playback damage reports, re-analyze aging media and scale scan evidence with the memory budget ([21acab3](https://github.com/DemianosHB/neodysk/commit/21acab3e1bc43bc89c336a9fb0aeded693b62241))
* **health:** merge playback-reported holes into the newest stored metadata ([774a6fc](https://github.com/DemianosHB/neodysk/commit/774a6fc24ade01dc4224d3e6444a1a6c51fe8aa3))
* **health:** re-analyze a file's media as it ages, not only once ([5127402](https://github.com/DemianosHB/neodysk/commit/5127402cb8bbeb045c9d0f663725fc1eda523bba))
* **health:** size the availability evidence cache from the scan's memory budget ([731ef84](https://github.com/DemianosHB/neodysk/commit/731ef84f022007fac6790207ca8632b2b9d090bc))
* hung mounts, slow readers and crash windows no longer stall reads or maintenance ([9c1cc03](https://github.com/DemianosHB/neodysk/commit/9c1cc03cd459ebab4195018cd112d768195a3fe4))
* **infinidysk:** close the runtime-stability ponytail markers from [#96](https://github.com/DemianosHB/neodysk/issues/96) ([66c454a](https://github.com/DemianosHB/neodysk/commit/66c454a04d92298dddb61b6889894de7cdb841d1))
* **mount:** close the four ponytail gaps tracked in [#89](https://github.com/DemianosHB/neodysk/issues/89) ([076aaf4](https://github.com/DemianosHB/neodysk/commit/076aaf48c89a635dd95a3d5ae237439147cf1944))
* **mount:** new and deleted files show in the mount immediately, and background limits apply from startup ([084ae57](https://github.com/DemianosHB/neodysk/commit/084ae57a1b11f014ae38223bf1a86a9f8a3b9947))
* **nntp:** a provider that serves another post's article under a segment's id is recognised as a wrong copy ([b83ccb9](https://github.com/DemianosHB/neodysk/commit/b83ccb93096a1c708d19604b78845e6732eb3a27)), closes [#162](https://github.com/DemianosHB/neodysk/issues/162)
* **nntp:** bound resolver lookups with their own timeout ([b8e4968](https://github.com/DemianosHB/neodysk/commit/b8e496802d2f4bf2b725866c5060ddfd95228a4e))
* **nntp:** count requests that never reached a provider ([1ffa14a](https://github.com/DemianosHB/neodysk/commit/1ffa14ab165f1ba424c005ddde79d38ed597da43))
* **nntp:** probe the remaining providers with STAT in parallel after a first miss ([ddbe904](https://github.com/DemianosHB/neodysk/commit/ddbe904020f1c2c16d33eb5ebc0c33856fdb289d))
* **queue:** charge an article's declared size before its request is sent ([13ce3e7](https://github.com/DemianosHB/neodysk/commit/13ce3e72ea9d755fffea34a2d02ec1d7862ff30f))
* **queue:** close the [#85](https://github.com/DemianosHB/neodysk/issues/85) ponytails in NZB parsing, import measurement, budgets and encrypted members ([09a5117](https://github.com/DemianosHB/neodysk/commit/09a5117925298e97dd8d0f511e95a343fe24b9dc))
* **queue:** let the transport ticket carry the import's request slot ([9306001](https://github.com/DemianosHB/neodysk/commit/9306001a7ce9806b0ba774a8e292d413e9d95d51))
* **queue:** map archives inside encrypted members through their decrypted volumes ([50873ea](https://github.com/DemianosHB/neodysk/commit/50873ea75060d7c1567943efa0d95e6a4db23c4d))
* **queue:** measure unevenly split files listed out of order ([4f499c0](https://github.com/DemianosHB/neodysk/commit/4f499c062dd91bbfa7c5ac09599a38a3fadfa3fa))
* **queue:** pin bzip2 0.5 for an allowed license ([173b1dc](https://github.com/DemianosHB/neodysk/commit/173b1dc3110ad06b96367a21ceb1d6c2ae46457d))
* **queue:** read bzip2-compressed NZBs and honour their declared encoding ([92ec01c](https://github.com/DemianosHB/neodysk/commit/92ec01c2861f7ac795450216ab0377fa2f6348bd))
* **queue:** report RAR4 for sets whose volumes detect as RAR4 at grouping ([580cd86](https://github.com/DemianosHB/neodysk/commit/580cd86569c242765cbd8ce166c9c6d757143e3f))
* **queue:** size the repair layout headroom from the posted part total ([22920b1](https://github.com/DemianosHB/neodysk/commit/22920b14b74517baa44e5e601b4b26fda187812a))
* **sab:** name an unnamed addurl job after the NZB's own meta name ([d758792](https://github.com/DemianosHB/neodysk/commit/d758792b98b05145b17a291adb53de68eb3b8eb5))
* **sab:** unnamed addurl jobs get the NZB's own name instead of a timestamp ([4b8c068](https://github.com/DemianosHB/neodysk/commit/4b8c0682df78faaea06fae780829f73e8a8d4ac8))
* **stream:** a provider's wrong-article copy is no longer played, joined or cached ([b396c40](https://github.com/DemianosHB/neodysk/commit/b396c408efd2b7fb23877195c35b44d3be8a4e1a))
* **stream:** a segment no longer plays as another post's article when another provider has the right one ([9012cbf](https://github.com/DemianosHB/neodysk/commit/9012cbfe573d0890ec39ee23af7afcf63e42ea51)), closes [#164](https://github.com/DemianosHB/neodysk/issues/164)
* **stream:** a wrong article kept in the segment cache is no longer played in place of the right one ([0dc2b4f](https://github.com/DemianosHB/neodysk/commit/0dc2b4f7e311f1d19e36f4dec89a373d278c96cc)), closes [#167](https://github.com/DemianosHB/neodysk/issues/167)
* **stream:** drop orphaned doc comment left by the [#163](https://github.com/DemianosHB/neodysk/issues/163) port ([d2bcb64](https://github.com/DemianosHB/neodysk/commit/d2bcb64c5ec1c6f1a6111f02baba398c18c60025))
* **stream:** playback no longer joins two providers' copies of a segment when the first one fails partway ([417e229](https://github.com/DemianosHB/neodysk/commit/417e2294f68cbcae141b5c8375a68eff80f9bfb4)), closes [#163](https://github.com/DemianosHB/neodysk/issues/163)
* time out hung DNS lookups, probe failover providers in parallel and size repair layout headroom from the posted parts ([842eede](https://github.com/DemianosHB/neodysk/commit/842eedeeab644cde4a717e1971b9ddb4922f28e6))
* **vfs:** fill stored archive-member gaps on the member's own packet grid ([bcf8c37](https://github.com/DemianosHB/neodysk/commit/bcf8c370f55cd88df922d0e8b684e01892393b65))
* **vfs:** tune the metadata cache size, widen large-article read-ahead by default and fill stored archive-member gaps on their own grid ([3039936](https://github.com/DemianosHB/neodysk/commit/3039936d98e214899d15aac4189e5f182c0a11ec))
* **webdav:** a paused or stuck player no longer keeps its read open forever ([5b1222f](https://github.com/DemianosHB/neodysk/commit/5b1222f15bd8b2f3f38f3296d7c90022987a4d04)), closes [#166](https://github.com/DemianosHB/neodysk/issues/166)


### Performance Improvements

* **stream:** disk-cache hits cost one lock and no blocking task per segment ([44b4bc5](https://github.com/DemianosHB/neodysk/commit/44b4bc556ba731dedff307567ab484c610f8f857))
* **stream:** refresh a disk-cache file's mtime at most once a minute per hit ([1476b35](https://github.com/DemianosHB/neodysk/commit/1476b3531f61d3184296bbcde7c08c4b4bf5f1a4))
* **vfs:** decrypt CryptReader batches in place without zero-fill ([22559c3](https://github.com/DemianosHB/neodysk/commit/22559c31661b21d6a9a8e0a8359d2dc4b4ff6616)), closes [#143](https://github.com/DemianosHB/neodysk/issues/143)
* **vfs:** encrypted archive members stream with fewer copies per read ([7d14a89](https://github.com/DemianosHB/neodysk/commit/7d14a89ee86181bdec34f01763db03c05331e96f))
* **vfs:** widen large-article read-ahead to twice the connections by default ([70c82b2](https://github.com/DemianosHB/neodysk/commit/70c82b2c0d936b853dc8c133004a7b0b8810f14f))

## [2.0.1](https://github.com/DemianosHB/neodysk/releases/tag/v2.0.1) (2026-11-30)

### Changes

* fix(vfs): tear down the reader when a session is closed ([#159](https://github.com/DemianosHB/neodysk/pull/159))
* fix(ci): read issue number from gh issue create URL output ([#161](https://github.com/DemianosHB/neodysk/pull/161))
* fix: time out hung DNS lookups, probe failover providers in parallel and size repair layout headroom from the posted parts ([#160](https://github.com/DemianosHB/neodysk/pull/160))

## [2.0.0-beta.11](https://github.com/infinidysk/infinidysk/compare/v2.0.0-beta.10...v2.0.0-beta.11) (2026-11-23)


### Features

* **health:** repair damaged files with PAR2 and show progress ([#1932](https://github.com/infinidysk/infinidysk/issues/1932)) ([f295533](https://github.com/infinidysk/infinidysk/commit/f295533fb7a5913710825e8327226ec4f4d1e9cc))
* **par2:** reconstruct and retain verified repair articles ([#1930](https://github.com/infinidysk/infinidysk/issues/1930)) ([442e586](https://github.com/infinidysk/infinidysk/commit/442e5865234e341165ddd340a26d360fe6061a19))
* **queue:** reconstruct damaged sources and serve repaired bytes ([#1931](https://github.com/infinidysk/infinidysk/issues/1931)) ([f9fa64d](https://github.com/infinidysk/infinidysk/commit/f9fa64d5f3b635a4d0402073f44d9347805b7971))
* **ui:** add dismissible GitHub star notice ([#1944](https://github.com/infinidysk/infinidysk/issues/1944)) ([b808f34](https://github.com/infinidysk/infinidysk/commit/b808f345c625305b978eb4c06492c28253d37251))
* **webdav:** let remote rclone mounts see library changes before their cache expires ([#1946](https://github.com/infinidysk/infinidysk/issues/1946)) ([e86be34](https://github.com/infinidysk/infinidysk/commit/e86be34153418790d540c724a671913b881fb16b))


### Bug Fixes

* **deps:** Bump jiff from 0.2.46 to 1.0.1 ([#1953](https://github.com/infinidysk/infinidysk/issues/1953)) ([d7be5de](https://github.com/infinidysk/infinidysk/commit/d7be5dea9afc974e9e9c07846fe78a6c7a02c0a3))
* **deps:** Bump nix from 0.31.3 to 0.32.0 ([#1945](https://github.com/infinidysk/infinidysk/issues/1945)) ([bfe39f0](https://github.com/infinidysk/infinidysk/commit/bfe39f0315a1dffec0eb521ae0741ba7cc3bdbb9))
* **deps:** Bump the cargo-minor-patch group across 1 directory with 4 updates ([#1941](https://github.com/infinidysk/infinidysk/issues/1941)) ([381efaf](https://github.com/infinidysk/infinidysk/commit/381efaff0df9cc6f4a1dc65503020f20da13a65e))
* **deps:** Bump the cargo-minor-patch group with 3 updates ([#1952](https://github.com/infinidysk/infinidysk/issues/1952)) ([b3c10d0](https://github.com/infinidysk/infinidysk/commit/b3c10d008deba993956cd424621db6548efeede9))
* **deps:** Bump the npm-minor-patch group in /ui with 2 updates ([#1940](https://github.com/infinidysk/infinidysk/issues/1940)) ([2de00c3](https://github.com/infinidysk/infinidysk/commit/2de00c3ec4ebf141ea6c52a77a121f8eb4f1d83f))
* **deps:** Bump the npm-minor-patch group in /ui with 3 updates ([#1950](https://github.com/infinidysk/infinidysk/issues/1950)) ([ceb9ad7](https://github.com/infinidysk/infinidysk/commit/ceb9ad7cbe82d224b285fb31a8eb5083061a36c6))
* **deps:** update libsqlite3-sys and remove its advisory waiver ([#1959](https://github.com/infinidysk/infinidysk/issues/1959)) ([6467f00](https://github.com/infinidysk/infinidysk/commit/6467f002ba063d507d62ca52f873834eeab4042f))
* **health:** stop a backlog of new files from delaying repairs of broken files ([#1938](https://github.com/infinidysk/infinidysk/issues/1938)) ([971099b](https://github.com/infinidysk/infinidysk/commit/971099bc4a0a3f59bb7df883ba6e6dd5a1134add))
* **mount:** use infinidysk-fuse 0.11.0 for bounded unmount ([#1958](https://github.com/infinidysk/infinidysk/issues/1958)) ([2d11474](https://github.com/infinidysk/infinidysk/commit/2d11474b250ea184df7fd7f96d066322a093ac45))
* **nntp:** keep idle provider connections quiet and close them cleanly ([#1961](https://github.com/infinidysk/infinidysk/issues/1961)) ([92545c9](https://github.com/infinidysk/infinidysk/commit/92545c92fbfe89b96f389ecc818084becee45b2f))
* **ui:** summarize Arr queue issues per Arr on the queue page ([#1943](https://github.com/infinidysk/infinidysk/issues/1943)) ([ff8937b](https://github.com/infinidysk/infinidysk/commit/ff8937b7fcf2e9e5b5fd746b182d08b1a117ecb0)), closes [#1928](https://github.com/infinidysk/infinidysk/issues/1928)


### Performance Improvements

* **stream:** let users release unused Linux memory after playback ([#1957](https://github.com/infinidysk/infinidysk/issues/1957)) ([c28389d](https://github.com/infinidysk/infinidysk/commit/c28389d1ff0b14817d376963f4ac43af957870a7))

## [2.0.0-beta.10](https://github.com/infinidysk/infinidysk/compare/v2.0.0-beta.9...v2.0.0-beta.10) (2026-11-17)


### Features

* **mount:** traces and support packs show where playback start-up time goes ([#1923](https://github.com/infinidysk/infinidysk/issues/1923)) ([53ba6cc](https://github.com/infinidysk/infinidysk/commit/53ba6cc5a2b85afa898ae3902f04ce89186c8d22))


### Bug Fixes

* **deps:** Bump the cargo-minor-patch group with 2 updates ([#1922](https://github.com/infinidysk/infinidysk/issues/1922)) ([60f2744](https://github.com/infinidysk/infinidysk/commit/60f274471dded75fe5b62e0f24ef2207031cbb04))
* **deps:** Bump the cargo-minor-patch group with 3 updates ([#1936](https://github.com/infinidysk/infinidysk/issues/1936)) ([1ff92fd](https://github.com/infinidysk/infinidysk/commit/1ff92fd84d54d693856f265b9060861857c5c732))
* **deps:** Bump the npm-minor-patch group in /ui with 6 updates ([#1935](https://github.com/infinidysk/infinidysk/issues/1935)) ([7156d0c](https://github.com/infinidysk/infinidysk/commit/7156d0c6c55947ed0d400e3e40f6571d41ea8887))
* **health:** search again when an accepted replacement fails while hidden ([#1927](https://github.com/infinidysk/infinidysk/issues/1927)) ([b07e7a7](https://github.com/infinidysk/infinidysk/commit/b07e7a79e0de802de92a4e93a776196fb58be4ad)), closes [#1926](https://github.com/infinidysk/infinidysk/issues/1926)
* **health:** skip media analysis requests for deleted files ([#1916](https://github.com/infinidysk/infinidysk/issues/1916)) ([a5b33db](https://github.com/infinidysk/infinidysk/commit/a5b33db6fafd2c34d7f2eca1e9b531b6ce871faa))
* **import:** checking the library no longer freezes the app ([#1934](https://github.com/infinidysk/infinidysk/issues/1934)) ([3f69590](https://github.com/infinidysk/infinidysk/commit/3f6959002ba7619fa2b9d1b4369de30b6f85cd6c))
* **stream:** reuse metadata scan data for library scans and playback ([#1914](https://github.com/infinidysk/infinidysk/issues/1914)) ([a248440](https://github.com/infinidysk/infinidysk/commit/a248440504a84c6d4a8dea2daff074b17320b1fa))

## [2.0.0-beta.9](https://github.com/infinidysk/infinidysk/compare/v2.0.0-beta.8...v2.0.0-beta.9) (2026-11-13)


### ⚠ BREAKING CHANGES

* **health:** health.check_percent no longer controls imports. health.import_check_percent defaults to 5; set it to your previous percentage to retain the same import depth, or to 100 to retain full import checks and the first-check handoff.

### Features

* **api:** inspect what an NZB contains without importing it ([#1904](https://github.com/infinidysk/infinidysk/issues/1904)) ([5a88f28](https://github.com/infinidysk/infinidysk/commit/5a88f28ac26fbee8659e20fd3af1e8fbcf21db2d))
* **api:** report memory.stat kinds, swap, /proc/self/status and raw segment-cache size in live resources ([#1902](https://github.com/infinidysk/infinidysk/issues/1902)) ([d300178](https://github.com/infinidysk/infinidysk/commit/d3001788c30b7b37c088c63a58fde21d6b88a73e))
* **health:** separate the import sample from the health sample ([#1901](https://github.com/infinidysk/infinidysk/issues/1901)) ([27b3a20](https://github.com/infinidysk/infinidysk/commit/27b3a206616b54dafea487b9739170ba5ae8522a)), closes [#1864](https://github.com/infinidysk/infinidysk/issues/1864)


### Bug Fixes

* **health:** forget the streaks of deleted files ([#1905](https://github.com/infinidysk/infinidysk/issues/1905)) ([4e1b17a](https://github.com/infinidysk/infinidysk/commit/4e1b17a50a2325beca21439b8f62af52b7c1564c))
* **mount:** the FUSE mount keeps serving after kernel errors and cleans up when it stops ([#1913](https://github.com/infinidysk/infinidysk/issues/1913)) ([2d28588](https://github.com/infinidysk/infinidysk/commit/2d2858837d778cd524c380cd2f8d964f4d9d8550))
* **nntp:** look up a provider's address once when opening many connections ([#1899](https://github.com/infinidysk/infinidysk/issues/1899)) ([f71df83](https://github.com/infinidysk/infinidysk/commit/f71df8362eb8481acee36d2598e769aeb0c3c1c2))
* **stream:** turning off the memory cache always empties it ([#1906](https://github.com/infinidysk/infinidysk/issues/1906)) ([419024b](https://github.com/infinidysk/infinidysk/commit/419024bc6b9817301c31bbb4cc044d48374dd5ad))


### Performance Improvements

* **health:** probe segments without cloning the file's list ([#1908](https://github.com/infinidysk/infinidysk/issues/1908)) ([72b2118](https://github.com/infinidysk/infinidysk/commit/72b211860c8f76ba4886d22f191c44b83fdbc46e))
* **queue:** take an uploaded NZB without copying it ([#1910](https://github.com/infinidysk/infinidysk/issues/1910)) ([1ebecc8](https://github.com/infinidysk/infinidysk/commit/1ebecc81ec59b44c2e1d3a311cf54ba3ddb3c66e))
* **queue:** use less memory while an NZB with many files imports ([#1907](https://github.com/infinidysk/infinidysk/issues/1907)) ([8833c5d](https://github.com/infinidysk/infinidysk/commit/8833c5dbbb7810b84d38fec349402e71c569dddc))
* **stream:** skip the progress channel of strict reads ([#1909](https://github.com/infinidysk/infinidysk/issues/1909)) ([73258be](https://github.com/infinidysk/infinidysk/commit/73258beec3360e96d76ba476f73d2a68524ffbd2))

## [2.0.0-beta.8](https://github.com/infinidysk/infinidysk/compare/v2.0.0-beta.7...v2.0.0-beta.8) (2026-11-11)


### Features

* **nntp:** 25 more providers to pick from when adding a server ([#1880](https://github.com/infinidysk/infinidysk/issues/1880)) ([0bd13e8](https://github.com/infinidysk/infinidysk/commit/0bd13e84efacfbafafffcf32b34fda42af8a9954))


### Bug Fixes

* **arr:** extend whole-library request timeouts to three minutes ([#1896](https://github.com/infinidysk/infinidysk/issues/1896)) ([6cd716a](https://github.com/infinidysk/infinidysk/commit/6cd716aec53d62b79f1bac4c29c173f648b8cd4a))
* **arr:** treat a connection the Arr drops mid-request as transient ([#1890](https://github.com/infinidysk/infinidysk/issues/1890)) ([766acc2](https://github.com/infinidysk/infinidysk/commit/766acc2d3aecb8a4ca50cc2e8f3654b188cb31b0))
* **nntp:** brief connection failures no longer shrink the provider pool ([#1883](https://github.com/infinidysk/infinidysk/issues/1883)) ([b77a82f](https://github.com/infinidysk/infinidysk/commit/b77a82f78d189065ff6ef8cc638abf291e59723e))
* **nntp:** report stalled provider connections accurately and bound login time ([#1887](https://github.com/infinidysk/infinidysk/issues/1887)) ([d1bb0af](https://github.com/infinidysk/infinidysk/commit/d1bb0afe99bf5a6d9f920e88ac2d8f4a23760e16))
* **nntp:** retry on a new connection when the server ends the session with 400 ([#1889](https://github.com/infinidysk/infinidysk/issues/1889)) ([6874a08](https://github.com/infinidysk/infinidysk/commit/6874a08c44adff6ec2a26e68f786f85366daf387))
* **nntp:** try another provider address when one does not answer ([#1891](https://github.com/infinidysk/infinidysk/issues/1891)) ([4ab40fc](https://github.com/infinidysk/infinidysk/commit/4ab40fcb495c9936bb2b3a3b1e05fefcbc243ce7))
* **nntp:** validate article offsets after the full part header arrives ([#1886](https://github.com/infinidysk/infinidysk/issues/1886)) ([5ac1ab2](https://github.com/infinidysk/infinidysk/commit/5ac1ab2b9c5556b441e7cc117722032016a7a3e2))
* **stream:** fetch a segment again when its read-ahead failed before the reader needed it ([#1888](https://github.com/infinidysk/infinidysk/issues/1888)) ([159efcb](https://github.com/infinidysk/infinidysk/commit/159efcbb1768f0d50e4b06d8e92271314ade8459))
* **ui:** cleanup shows how many empty folders it removed, and cancel stops it ([#1884](https://github.com/infinidysk/infinidysk/issues/1884)) ([6c0f572](https://github.com/infinidysk/infinidysk/commit/6c0f572741163456d5533819e4e8babe87b98fa2))
* **ui:** provider outages show for their full length in every window, including All time ([#1885](https://github.com/infinidysk/infinidysk/issues/1885)) ([ba9fb1a](https://github.com/infinidysk/infinidysk/commit/ba9fb1a2204c7d26c492447a41826ffa49d9540e))
* **webdav:** log why a stream was cut short ([#1892](https://github.com/infinidysk/infinidysk/issues/1892)) ([78ed0b7](https://github.com/infinidysk/infinidysk/commit/78ed0b7c81dcdb8f42d7ba2d87648f8fa8dc3314))


### Performance Improvements

* **webdav:** faster streaming when segments do not line up with response chunks ([#1893](https://github.com/infinidysk/infinidysk/issues/1893)) ([c1f2b40](https://github.com/infinidysk/infinidysk/commit/c1f2b40d2ac4e2f7f3e1f1370221428c1573aacb))


### Reverts

* **webdav:** stream response bytes through the 256 KiB buffer again ([#1895](https://github.com/infinidysk/infinidysk/issues/1895)) ([2aef6a6](https://github.com/infinidysk/infinidysk/commit/2aef6a6bbc590963dc4ece3b45b9c5acc1fb328f))

## [2.0.0-beta.7](https://github.com/infinidysk/infinidysk/compare/v2.0.0-beta.6...v2.0.0-beta.7) (2026-11-10)


### Features

* **queue:** import NZBs that contain another NZB ([#1875](https://github.com/infinidysk/infinidysk/issues/1875)) ([db91586](https://github.com/infinidysk/infinidysk/commit/db915861fa075483721e9cf1fd7ef6983e7016c2))
* **ui:** remind you to remove 1.x data after the upgrade, with its estimated disk usage ([#1876](https://github.com/infinidysk/infinidysk/issues/1876)) ([eebad20](https://github.com/infinidysk/infinidysk/commit/eebad20e14e0e7739a50757a22e68000db5b99da))
* **ui:** the queue no longer shows failed imports older than a day unless you filter for them ([#1865](https://github.com/infinidysk/infinidysk/issues/1865)) ([2db9609](https://github.com/infinidysk/infinidysk/commit/2db96096a071f31edf0ce38ee0be21bd3175b30c))


### Bug Fixes

* **arr:** Radarr and other Arrs save the infinidysk webhook even when they cannot reach it yet ([#1861](https://github.com/infinidysk/infinidysk/issues/1861)) ([e3e0507](https://github.com/infinidysk/infinidysk/commit/e3e0507366d9e17abda275018644d3aa92f069f2))
* **deps:** Bump fuse3 from 0.9.0 to 0.10.0 ([#1873](https://github.com/infinidysk/infinidysk/issues/1873)) ([6ef351a](https://github.com/infinidysk/infinidysk/commit/6ef351a177ab9e950ddaf4e6e8229990c56cdcf5))
* **deps:** Bump the cargo-minor-patch group with 4 updates ([#1872](https://github.com/infinidysk/infinidysk/issues/1872)) ([fc62ad5](https://github.com/infinidysk/infinidysk/commit/fc62ad52f375ac8dd5773a977a171986c66d1cf3))
* **deps:** Bump the npm-minor-patch group in /ui with 4 updates ([#1869](https://github.com/infinidysk/infinidysk/issues/1869)) ([6bb8e3a](https://github.com/infinidysk/infinidysk/commit/6bb8e3a56d213f1a6e0364241e6a7b72b45e1136))
* **health:** hold the write permit only while health work writes ([#1868](https://github.com/infinidysk/infinidysk/issues/1868)) ([07a61e5](https://github.com/infinidysk/infinidysk/commit/07a61e5c2edf9b2009357f587b46fc7c841b1ee5))
* **health:** repairs follow the Arr's own search instead of always waiting two minutes ([#1867](https://github.com/infinidysk/infinidysk/issues/1867)) ([9b6ae7a](https://github.com/infinidysk/infinidysk/commit/9b6ae7a7758499d692d1181573784a83a5c40dec))
* **import:** measure a pending volume when a known size cannot fit its articles ([#1878](https://github.com/infinidysk/infinidysk/issues/1878)) ([180f9ab](https://github.com/infinidysk/infinidysk/commit/180f9abf1eddd581a6257da7a5e8ca021a19ea92))
* **import:** the import report shows progress instead of a silent console ([#1877](https://github.com/infinidysk/infinidysk/issues/1877)) ([b29bc25](https://github.com/infinidysk/infinidysk/commit/b29bc257bd0ecf55b025fc8027f74a4e41e963ea))
* **mount:** distinguish failed tuning writes from external tuning ([#1866](https://github.com/infinidysk/infinidysk/issues/1866)) ([3bee375](https://github.com/infinidysk/infinidysk/commit/3bee3758d2602bc8a003b93298c453550c114883))
* **ui:** clearer status and failure reasons on phones, and a missing-articles rate that reflects playback ([#1874](https://github.com/infinidysk/infinidysk/issues/1874)) ([6b6dcad](https://github.com/infinidysk/infinidysk/commit/6b6dcad9092a08f0a3792e879fd27e6737fd9b7d))

## [2.0.0-beta.6](https://github.com/infinidysk/infinidysk/compare/v2.0.0-beta.5...v2.0.0-beta.6) (2026-11-06)


### Features

* **db:** choose where infinidysk keeps its database and files ([#1858](https://github.com/infinidysk/infinidysk/issues/1858)) ([c1f6f93](https://github.com/infinidysk/infinidysk/commit/c1f6f936462bd2e2a003971ff67c88dd28e331fe))
* **ui:** the Queue link shows when a download needs you in the Arr ([#1849](https://github.com/infinidysk/infinidysk/issues/1849)) ([2c1a095](https://github.com/infinidysk/infinidysk/commit/2c1a0953d2aa2a3c06f1044a8255c07dad959b22))


### Bug Fixes

* **api:** link the update notice to the release notes of the newer tag ([#1860](https://github.com/infinidysk/infinidysk/issues/1860)) ([005812a](https://github.com/infinidysk/infinidysk/commit/005812a4248f4d5685257dd76dbb429181e4aff2))
* **ui:** open tabs no longer flood the server with refreshes during large cleanups ([#1850](https://github.com/infinidysk/infinidysk/issues/1850)) ([ae1b19c](https://github.com/infinidysk/infinidysk/commit/ae1b19ca39a4d3abddc81484a7fadd74177393c5))


### Performance Improvements

* **db:** index the health summary count ([#1851](https://github.com/infinidysk/infinidysk/issues/1851)) ([ca5c4d0](https://github.com/infinidysk/infinidysk/commit/ca5c4d03437eb343890301a542ec8d17d3932675))
* **queue:** imports into large categories no longer read every existing folder ([#1856](https://github.com/infinidysk/infinidysk/issues/1856)) ([3402409](https://github.com/infinidysk/infinidysk/commit/340240947b71cd7f5c99e8fb5fd66dfa8c1b4e88))


### Build System

* publish Linux binary archives with each release ([#1859](https://github.com/infinidysk/infinidysk/issues/1859)) ([cdedc4b](https://github.com/infinidysk/infinidysk/commit/cdedc4b4deb7fef5abed4b15c907cddda8870759))

## [2.0.0-beta.5](https://github.com/infinidysk/infinidysk/compare/v2.0.0-beta.4...v2.0.0-beta.5) (2026-11-06)


### Features

* **api:** better Lidarr support: more audio formats, faster cleanup after album deletes, and a tagging warning ([#1838](https://github.com/infinidysk/infinidysk/issues/1838)) ([e138a06](https://github.com/infinidysk/infinidysk/commit/e138a062aa1df9f9a85a0aaecf532a2e060fbc98))
* **arr:** support Sonarr v5 ([#1833](https://github.com/infinidysk/infinidysk/issues/1833)) ([b743f54](https://github.com/infinidysk/infinidysk/commit/b743f544313a0ad447687c8bcd7a678abab56a63))
* **auth:** show your identity provider's name on the SSO sign-in button ([#1835](https://github.com/infinidysk/infinidysk/issues/1835)) ([1845fe8](https://github.com/infinidysk/infinidysk/commit/1845fe8182b8f084da671ca399a12bff028500d0))
* **mount:** turn off the built-in FUSE mount when you do not need it, without warnings ([#1841](https://github.com/infinidysk/infinidysk/issues/1841)) ([d721677](https://github.com/infinidysk/infinidysk/commit/d721677513bc8f0e23005450114a2a6f93ea7379))


### Bug Fixes

* **db:** cleanup runs on SQLite no longer stop when other work writes to the database ([#1840](https://github.com/infinidysk/infinidysk/issues/1840)) ([6d676ab](https://github.com/infinidysk/infinidysk/commit/6d676ab28a308139bcf8c3d12e3446c91fd11837))
* **db:** failed maintenance runs and API errors now say what the database reported ([#1839](https://github.com/infinidysk/infinidysk/issues/1839)) ([43ac7fd](https://github.com/infinidysk/infinidysk/commit/43ac7fd1f399ef79ae9032c01e4276ef487a3924))
* **deps:** Bump the npm-minor-patch group in /ui with 3 updates ([#1844](https://github.com/infinidysk/infinidysk/issues/1844)) ([ba17029](https://github.com/infinidysk/infinidysk/commit/ba17029c9e28fd63a39ec257dbbed551f71c31cb))
* **health:** broken files from an Arr that cannot repair them are kept for you instead of deleted ([#1837](https://github.com/infinidysk/infinidysk/issues/1837)) ([c3bd0ba](https://github.com/infinidysk/infinidysk/commit/c3bd0baf90b13846da6aca35e26f945b106385e4))

## [2.0.0-beta.4](https://github.com/infinidysk/infinidysk/compare/v2.0.0-beta.3...v2.0.0-beta.4) (2026-11-05)


### ⚠ BREAKING CHANGES

* **api:** infinidysk no longer starts while a Readarr Arr instance is configured. Before upgrading, remove Readarr instances or change them to Chaptarr in Settings > Arr instances. If already upgraded, start the previous version to do so, or override the list with INFINIDYSK__ARR_INSTANCES.

### Features

* **api:** support Chaptarr instead of the abandoned Readarr ([#1827](https://github.com/infinidysk/infinidysk/issues/1827)) ([24e55b5](https://github.com/infinidysk/infinidysk/commit/24e55b51b6843a7df13364c2a310d77cf36a999c))
* **nntp:** add the news-central.giganews.com server to the Giganews profile ([#1824](https://github.com/infinidysk/infinidysk/issues/1824)) ([028d6fb](https://github.com/infinidysk/infinidysk/commit/028d6fb3663d9a266396ecd39cf7cc17e94bb98d))
* **ui:** backups get their own settings page ([#1826](https://github.com/infinidysk/infinidysk/issues/1826)) ([343cd7f](https://github.com/infinidysk/infinidysk/commit/343cd7f3340c5a0b3320cdec91f65c8e6a54d058))


### Bug Fixes

* **health:** a provider outage no longer marks good files as damaged ([#1829](https://github.com/infinidysk/infinidysk/issues/1829)) ([e8963ed](https://github.com/infinidysk/infinidysk/commit/e8963edac9355be750a6073988403993cd3986a9))
* **health:** repairs no longer replace a newer file the Arr imported from another download ([#1832](https://github.com/infinidysk/infinidysk/issues/1832)) ([107cabe](https://github.com/infinidysk/infinidysk/commit/107cabe2704dcb0ad23e703c4a36fc816ed64b57))
* **mount:** keep files referenced by legacy library links ([#1828](https://github.com/infinidysk/infinidysk/issues/1828)) ([4e1c914](https://github.com/infinidysk/infinidysk/commit/4e1c914b7ad927bbf205126199ff9955981ef2bc))
* **ui:** stalls on the overview count only pauses a viewer would notice ([#1830](https://github.com/infinidysk/infinidysk/issues/1830)) ([317497d](https://github.com/infinidysk/infinidysk/commit/317497d5cc93c013315f95b24172db5f271533e5))
* **webdav:** completed downloads no longer reappear right after an Arr import deletes them ([#1821](https://github.com/infinidysk/infinidysk/issues/1821)) ([41fb2f0](https://github.com/infinidysk/infinidysk/commit/41fb2f0d1878b80a2197dafe332e0d7a11a4bdf4))

## [2.0.0-beta.3](https://github.com/infinidysk/infinidysk/compare/v2.0.0-beta.2...v2.0.0-beta.3) (2026-11-05)


### Features

* **auth:** sign in with single sign-on (OIDC), carried over from 1.x ([#1812](https://github.com/infinidysk/infinidysk/issues/1812)) ([4fc3b6a](https://github.com/infinidysk/infinidysk/commit/4fc3b6a4e834c478313466e1af95aa9bbf0b7350))
* **import:** upgrade 1.x installs that keep their data in PostgreSQL ([#1815](https://github.com/infinidysk/infinidysk/issues/1815)) ([6ee6cbf](https://github.com/infinidysk/infinidysk/commit/6ee6cbfc686a4be55d4f04afcc4ce74af634d35a))


### Bug Fixes

* **arr:** skip the automatic-search wait when no release was blocklisted ([#1817](https://github.com/infinidysk/infinidysk/issues/1817)) ([23be919](https://github.com/infinidysk/infinidysk/commit/23be9194448dbb028bee7cb4c21378f2357610c2))
* **ui:** memory overview no longer counts reclaimable kernel cache as app memory ([#1813](https://github.com/infinidysk/infinidysk/issues/1813)) ([d4f5daf](https://github.com/infinidysk/infinidysk/commit/d4f5daf5991447d2726a5b22d9232c5d9c265c94))
* **ui:** season packs no longer repeat the same Arr import message per episode ([#1811](https://github.com/infinidysk/infinidysk/issues/1811)) ([c141857](https://github.com/infinidysk/infinidysk/commit/c1418571699a19c0ac9c60c2b60ba3353aa24c25))

## [2.0.0-beta.2](https://github.com/infinidysk/infinidysk/compare/v2.0.0-beta.1...v2.0.0-beta.2) (2026-11-04)


### Features

* **db:** back up your database nightly and restore it from the Maintenance page ([#1809](https://github.com/infinidysk/infinidysk/issues/1809)) ([0c40be7](https://github.com/infinidysk/infinidysk/commit/0c40be7d06360f75e2bca544b940744212ea6357))
* **db:** move from SQLite to PostgreSQL from the settings page ([#1807](https://github.com/infinidysk/infinidysk/issues/1807)) ([20a87fb](https://github.com/infinidysk/infinidysk/commit/20a87fbbb770026a549acd335c350ce01cb353c6))
* **mount:** read history shows which app started ffmpeg or ffprobe ([#1791](https://github.com/infinidysk/infinidysk/issues/1791)) ([25e114a](https://github.com/infinidysk/infinidysk/commit/25e114ac59e4738f9594a30c4ccb30d98d945817))
* **ui:** overview activity shows download speed by workload as bars ([#1810](https://github.com/infinidysk/infinidysk/issues/1810)) ([dfa8146](https://github.com/infinidysk/infinidysk/commit/dfa81468bc7504bea4c00f7c3f4c3d83849ff93b))


### Bug Fixes

* **api:** an unresponsive STRM folder no longer freezes settings and the SAB API ([#1795](https://github.com/infinidysk/infinidysk/issues/1795)) ([a7eb784](https://github.com/infinidysk/infinidysk/commit/a7eb784e4e39b7db6850817a00bac2ef3b2b1332))
* **api:** Arrs that start after InfiniDysk now connect without a restart ([#1806](https://github.com/infinidysk/infinidysk/issues/1806)) ([ba4972f](https://github.com/infinidysk/infinidysk/commit/ba4972f6a813f765cb49847098e489644735b9d9))
* **archive:** malformed 7z headers can no longer hang or exhaust memory during import ([#1794](https://github.com/infinidysk/infinidysk/issues/1794)) ([7091745](https://github.com/infinidysk/infinidysk/commit/7091745063ffba6feb7826191f9fea16a219be54))
* **arr:** files imported by a second Arr are no longer deleted by cleanup of the first ([#1802](https://github.com/infinidysk/infinidysk/issues/1802)) ([3464a0c](https://github.com/infinidysk/infinidysk/commit/3464a0c14d3f0187e113c962b132e267c42ec5de))
* **import:** migrate large legacy metadata without size-based skips ([#1797](https://github.com/infinidysk/infinidysk/issues/1797)) ([29f8e2f](https://github.com/infinidysk/infinidysk/commit/29f8e2f4b9eb83f4cfc41fc739b1e853321a9534))
* **import:** migration no longer follows symlinks out of the old config folder ([#1796](https://github.com/infinidysk/infinidysk/issues/1796)) ([a877923](https://github.com/infinidysk/infinidysk/commit/a877923a8bb0cbaacf7f71662bd1f8bd4747c6bf))
* **import:** reject Arr paths that climb out of a library folder ([#1800](https://github.com/infinidysk/infinidysk/issues/1800)) ([fe058ed](https://github.com/infinidysk/infinidysk/commit/fe058edfa5dcd20dc2b98ce2bce766d2ba54d053))
* **import:** upgrading from 1.x shows progress while it checks your library instead of looking stuck ([#1799](https://github.com/infinidysk/infinidysk/issues/1799)) ([53bd352](https://github.com/infinidysk/infinidysk/commit/53bd3524485eed2339fe61669eb0985066f356d0))
* **nntp:** fail over on articles that end before their announced size ([#1805](https://github.com/infinidysk/infinidysk/issues/1805)) ([27ce044](https://github.com/infinidysk/infinidysk/commit/27ce0448d4b6a27f4ffe990dadf2b195c29d72e5))
* **par2:** index large PAR2 sets without quadratic lookups ([#1801](https://github.com/infinidysk/infinidysk/issues/1801)) ([8c1fdff](https://github.com/infinidysk/infinidysk/commit/8c1fdff880d8693bb1b4081580587aa209794f67))
* **queue:** bound outstanding import tasks ([#1803](https://github.com/infinidysk/infinidysk/issues/1803)) ([1155315](https://github.com/infinidysk/infinidysk/commit/11553154af8a75c533527c85a6679078115a780c))
* **queue:** limit concurrent archive key derivations ([#1804](https://github.com/infinidysk/infinidysk/issues/1804)) ([6073369](https://github.com/infinidysk/infinidysk/commit/607336974219104987752825e99fd17ba9c6ae4a))
* **queue:** STRM and library files are no longer written through symlinked subfolders ([#1798](https://github.com/infinidysk/infinidysk/issues/1798)) ([b030f90](https://github.com/infinidysk/infinidysk/commit/b030f9001a1bccd85ad223533ee7c6cd10753117))
* **queue:** STRM cleanup and writes no longer follow planted paths out of the STRM folder ([#1793](https://github.com/infinidysk/infinidysk/issues/1793)) ([ce0868e](https://github.com/infinidysk/infinidysk/commit/ce0868e4175c58dba3a9611d462847938482324d))

## [2.0.0-beta.1](https://github.com/infinidysk/infinidysk/compare/v2.0.0-alpha.17...v2.0.0-beta.1) (2026-11-03)

### Beta

* InfiniDysk 2.0 is now in beta. It is a rewrite in Rust: one native binary with the server, the web UI and a built-in FUSE mount. It speaks the same SABnzbd API and serves the same WebDAV paths as 1.x, so Arr apps and media servers see no difference ([What's new in 2.x](https://www.infinidysk.com/v2/whats-new/))
* The image is ghcr.io/infinidysk/infinidysk-next:v2.0.0-beta.1 for Linux x64 and arm64. The edge tag is always the newest 2.x release; there is no latest tag until 2.0.0 ([Run with Docker](https://www.infinidysk.com/v2/install/docker/))

### Upgrading from 1.x

* Moving from 1.x to 2.x is a breaking change with manual steps: copy your config, run the import, and replace the rclone sidecar with the built-in mount. Changing the image name alone is not an upgrade ([Before you upgrade](https://www.infinidysk.com/v2/upgrade/))
* Some 1.x features are not in 2.x yet ([Feature comparison](https://www.infinidysk.com/v2/whats-new/#feature-comparison))
* 1.x continues on the v1 branch with bug fixes only and keeps the ghcr.io/infinidysk/infinidysk image and all its tags ([Looking for 1.x?](https://github.com/infinidysk/infinidysk#looking-for-1x))

### Other changes

* **ui:** update @tanstack/react-query, fast-uri, qs and systeminformation

### Reporting problems

* Open a GitHub issue (the bug form asks which version you run) or ask on Discord ([Reporting a bug](https://www.infinidysk.com/v2/help/reporting/))

## 2.0.0-alpha.17 (2026-11-02)


### Bug Fixes

* **stream:** keep disk cache writes the startup scan used to delete
* **stream:** keep reading the disk cache after its directory link changes
* **stream:** stop a reopened disk cache deleting writes still in progress

## 2.0.0-alpha.16 (2026-11-02)


### Features

* **docker:** containers report healthy only once the mount and database are ready


### Bug Fixes

* **ui:** ignore extension scripts when checking for updates
* **ui:** keep activity visible beside large spikes
* **ui:** keep the read position bar at a fixed width
* **ui:** show playback in green and health checks in blue on the activity graph

## 2.0.0-alpha.15 (2026-11-01)


### Features

* **api:** check provider logins and report each provider's connection state
* **api:** search and filter health and import history
* **health:** repair through Lidarr and Whisparr
* **ui:** explain each health state on the Health page
* **ui:** search and filter import and health history
* **ui:** show which providers serve each read in progress
* **ui:** test provider connections and show their state


### Bug Fixes

* **deps:** bump the cargo-minor-patch group with 3 updates
* **health:** check ebooks instead of ignoring them
* **import:** check imported files with recorded misses right away
* **ui:** align overview read rows and drop the activity chart's y-axis
* **ui:** bigger tap targets for slider thumbs, Advanced settings and inline links
* **ui:** call the stats library card Library and make provider settings a button
* **ui:** clearer provider name and Arr download-client hints
* **ui:** fill the system card grid and give the mount path room on phones
* **ui:** full-width editor sheets on phones and an explicit provider pick
* **ui:** name 1.x STRM links plainly and hide the notice when unused
* **ui:** one split button to start read traces
* **ui:** readable maintenance errors, relative run times and why Run now is off
* **ui:** show a dash for empty explorer cells and explain a missing import time
* **ui:** show provider misses as warnings on stats
* **ui:** show which performance settings the environment sets
* **ui:** stop the update banner from reloading every page
* **ui:** tidy phone layouts on overview, providers and explorer
* **ui:** type delete to run unlinked-file removal by hand

## 2.0.0-alpha.14 (2026-11-01)


### Features

* **ui:** show disk cache use and health on the System page
* **ui:** show release notes from the System page


### Bug Fixes

* **api:** let empty folders of categories no longer offered be removed
* **ui:** color the wordmark on the sign-in and setup screens
* **ui:** keep unsaved settings when saved settings change underneath
* **ui:** reload open tabs onto a new version after an upgrade
* **ui:** show the release folder for obfuscated file names
* **ui:** tuck reader process ids behind an info tip

## 2.0.0-alpha.13 (2026-11-01)


### Features

* **import:** serve upgrade progress while importing C# data


### Bug Fixes

* **api:** check the public image registry for newer releases
* **import:** upgraded installs bring back files with an extra listed article
* **ui:** preserve the app when upgrade status refresh fails


### Performance Improvements

* **import:** reuse matching measured volume geometry

## 2.0.0-alpha.12 (2026-11-01)


### Bug Fixes

* **import:** upgrades carry over archive files with wrong sizes in their posts again
* **import:** upgrades no longer hide a missing article in archive volumes that match an earlier volume's size
* **stream:** hedge pending responses when the preferred provider has spare capacity

## 2.0.0-alpha.11 (2026-10-31)


### Bug Fixes

* **import:** restore more skipped upgrade files and correct log ownership

## 2.0.0-alpha.10 (2026-10-31)


### Features

* **health:** count a 100% import as the first health check
* **import:** note that WebDAV deletes stop working after upgrading from a writable C# setup
* **ui:** explain what the health sample size covers


### Bug Fixes

* **auth:** accept the admin username in any case, as 1.x did
* **queue:** posts with wrong yEnc file sizes now import, and upgrades bring back files they skipped

## 2.0.0-alpha.9 (2026-10-30)


### Features

* **api:** say which setting a validation error is about
* **ui:** add a Stats page and show what needs attention on Overview
* **ui:** color dysk in the sidebar wordmark
* **ui:** edit providers in a side sheet
* **ui:** lay settings out as grouped panels
* **ui:** manage Arr instances in a list and side sheet
* **ui:** merge Admin API and Authentication into Access
* **ui:** move Support to the System page
* **ui:** move the download speed limit to Performance
* **ui:** show connection details on WebDAV, Download client and Mount
* **ui:** split Library settings from Imports
* **ui:** switch experiments on and off in Settings
* **ui:** tidy provider row and header actions


### Bug Fixes

* **archive:** key RAR archives with the first 127 password characters
* **deps:** bump crc32fast
* **stream:** keep win-floor out of analysis reads
* **stream:** stop speculative fetches past bounded read ranges
* **ui:** fit explorer, queue and logs on phones; tidy stats and health empty states
* **ui:** fit tables on phones and follow the design system on queue, explorer, health, system and stats
* **ui:** fix settings copy and placeholders
* **ui:** format sizes the same way on Performance
* **ui:** give icon-only buttons tooltips and specific names
* **ui:** harden settings forms
* **ui:** keep text on the type scale
* **ui:** keep the live status in the sidebar footer
* **ui:** link the health-checks-off notice to health settings
* **ui:** make preset cards one radio group
* **ui:** make sign-in errors, focus and button contrast accessible
* **ui:** mobile menu scrolls and closes on every navigation
* **ui:** page titles, skip link and screen-reader labels in the shell
* **ui:** put the WebDAV password beside its label
* **ui:** readable warning and success text in light theme
* **ui:** rename Report 1970 file dates to Disable file timestamps
* **ui:** shorten settings hints
* **ui:** show maintenance run reasons
* **ui:** show recent reads ten at a time
* **ui:** show server validation errors on their field
* **ui:** show the provider speed test as a row button
* **ui:** use the Advanced settings toggle in Performance


### Performance Improvements

* **nntp:** add pipe-weight experiment that charges large articles more download slots
* **nntp:** charge large playback articles one download slot per MB
* **ui:** load app pages on demand so sign-in renders first

## 2.0.0-alpha.8 (2026-10-27)


### Features

* **mount:** optional 1970 file dates to match rclone --no-modtime mounts


### Bug Fixes

* **api:** show why an Arr rejected a request
* **mount:** answer GETATTR on an open file from its handle
* **mount:** keep the FUSE session at error when RUST_LOG is set
* **stream:** stream progress only for the two segments read next


### Performance Improvements

* **db:** skip the idle-connection ping before SQLite queries
* **mount:** read kernel requests without a blocking-pool hop when running as root
* **mount:** stop revalidating fixed directories every second
* **nntp:** share decoded bodies with the memory cache instead of copying them
* **queue:** parse PAR2 index articles once as they arrive
* reopen files without re-reading their metadata
* **stream:** skip a body copy on each disk cache write and hit

## 2.0.0-alpha.7 (2026-10-26)


### Features

* **ui:** show warm provider connections in the sidebar


### Bug Fixes

* **mount:** allow group members to unlink completed symlinks
* **mount:** stop FUSE reads stalling forever behind a busy-reader probe
* **nntp:** log what a provider replied when it sends an unexpected response
* **nntp:** retain connection headroom during background requests
* **queue:** group old-style RAR volumes past .r99 with their set
* **queue:** import files whose NZB lists a part twice
* **queue:** stop the article check at the first missing segment of a media file
* **queue:** time out STRM directory checks and writes during handoff
* **ui:** copy keys and stream links on plain-HTTP LAN addresses

## 2.0.0-alpha.6 (2026-10-25)


### Features

* **api:** warn when a read stalls and add stall details to live status
* **mount:** report the effective kernel FUSE limits and queue
* **nntp:** show what each busy provider connection is waiting for
* **stream:** show which stage each waiting read is stuck in
* **ui:** restart from settings to apply startup-only changes


### Bug Fixes

* **deps:** bump the cargo-minor-patch group with 2 updates
* **deps:** bump the npm-minor-patch group in /ui with 6 updates
* **deps:** update ctutils to 0.4.4 for RUSTSEC-2026-0385
* **import:** refuse C# installs older than v1.3.0 before reading their schema
* **stream:** never let a blocked read wait on the read-ahead budget
* **stream:** warn about misaligned segments once a minute per file
* **ui:** make settings usable on touch and guard unsaved changes


### Build System

* **deps:** bump rust-toolchain from 1.99.0 to 1.99.1

## 2.0.0-alpha.5 (2026-10-23)


### Features

* **health:** remove dead library links and have the Arr search again
* **health:** repair migrated files that have no download through the Arr that links them
* **ui:** mark service restarts in the logs
* **ui:** show queue and action-needed counts in the sidebar nav


### Bug Fixes

* **api:** record owners of earlier imports as soon as the Arr is reachable
* **health:** a renamed file no longer counts as replaced
* **health:** never delete a migrated file before its Arrs were asked
* **import:** bring back skipped migrated files the library still links to
* **import:** carry over migrated files whose C# segment list lacks an article
* **import:** find the Arr download of migrated files so broken ones get replaced
* **import:** keep broken migrated files for review instead of deleting them
* **import:** keep broken unowned files for review on installs already migrated from C#
* **import:** list every file the C# import left out
* **import:** recognise library links into the C# mount folder when the mount moved
* **mount:** keep out-of-order kernel reads from resetting the read-ahead
* **nntp:** an article the NZB never listed counts as missing
* **ui:** reword the setting for broken files not imported by an Arr
* **ui:** say nothing to reclaim when compacting a database is skipped
* **ui:** show the maintenance window in the server's time zone

## 2.0.0-alpha.4 (2026-10-23)


### Features

* **api:** remove unlinked files as a scheduled maintenance job
* **db:** compact the databases in the maintenance window
* **import:** carry over the C# unlinked-file cleanup schedule
* **import:** carry the C# download limit over
* **nntp:** cap total download speed from providers
* **ui:** download limit under Settings &gt; Network
* **ui:** explain stalls in the recent reads table
* **ui:** list Maintenance under System in settings
* **ui:** maintenance page with remove unlinked files
* **ui:** move live activity to the middle of the sidebar and shorten the version label


### Bug Fixes

* **api:** give maintenance schemas unique names and query paging params
* **db:** pause background writes while compacting the database
* **health:** catch articles that decode but belong to another part of the file
* **ui:** clearer maintenance job description and schedule toggle
* **ui:** connections in use never exceeds the connection limit


### Performance Improvements

* **db:** keep query planner statistics fresh
* **mount:** cap max playback read-ahead memory at 2000 MB
* **mount:** size preset read-ahead memory for 5, 10 and 20 streams


### Refactors

* **health:** call broken files no Arr imported "unowned"

## 2.0.0-alpha.3 (2026-10-22)


### Features

* **queue:** show import progress and time left


### Bug Fixes

* **health:** judge a segment by the message-id playback reads
* **mount:** serve modified times in whole seconds
* **queue:** blame the NZB, not the providers, when it lacks a file's first segment
* **queue:** fail NZBs that lack segments without downloading the whole file
* **queue:** import obfuscated RAR sets listed out of order
* **queue:** leave out an incomplete non-media RAR member instead of failing the job
* **queue:** wait out the retry backoff when a job's result cannot be written
* **sab:** accept the speedlimit command and ignore it
* **stream:** report a corrupt segment even after the reader streamed past it
* **ui:** keep the explorer video player inside its window


### Performance Improvements

* **queue:** parse, hash and compress NZBs off the async runtime

## 2.0.0-alpha.2 (2026-10-22)


### Bug Fixes

* **import:** read C# times in the container's time zone
* **stream:** hedge a slow last segment


### Performance Improvements

* **nntp:** send hedges only to idle connections
* **stream:** read 60 MB ahead by default

## 2.0.0-alpha.1 (2026-10-21)


### ⚠ BREAKING CHANGES

* **db:** databases created by earlier pre-releases no longer open. Back up the config directory (database, -wal and metrics files), then start with a new database.

### Features

* **api:** add DB-backed settings with an authoritative env overlay, catalog providers and arr instances
* **api:** add per-file read history, most-read files and workload split
* **api:** add provider speed test and pipeline auto-tune
* **api:** add public URL setting under network
* **api:** add read, import, health and cache trends and usage by app to the overview
* **api:** admin API with OpenAPI document and live settings
* **api:** discover which Arr download clients point at this installation
* **api:** download queued and finished NZBs and retry failed jobs from the queue page
* **api:** explorer API with signed player links
* **api:** export redacted traces for bug reports
* **api:** keep logs across restarts
* **api:** list rejected releases and report stuck counts on queued jobs
* **api:** live updates over server-sent events
* **api:** provider download quotas with monthly or block resets, and a timed speed test
* **api:** record usage metrics with live samples, overview history and Prometheus export
* **api:** report container CPU and memory in live metrics
* **api:** reveal stored API and download keys in settings
* **api:** richer overview metrics with per-provider series, records, catalogue and live minute totals
* **api:** run the server with the SAB API and WebDAV on one port, the queue worker and the FUSE mount
* **api:** toggle read tracing and download traces
* **api:** trust local network ranges as reverse proxies by default
* **api:** upload NZBs into a category through the admin API
* **archive:** add a sans-I/O RAR4/RAR5 header scanner that maps members to byte ranges
* **archive:** read 7z headers, including LZMA-encoded ones, and map stored members to byte ranges
* **arr:** clear stuck imports from Arr queues
* **arr:** reconcile owned files against each Arr's library daily
* **arr:** record owners of earlier imports from each Arr's history
* **arr:** register webhooks and delete items their Arr deleted
* **auth:** admin account with argon2id, signed session cookies and an admin API key
* **auth:** let sign-in be required always, off for local addresses, or off
* **core:** add item ids, file metadata and the versioned zstd blob format
* **db:** add SQLite and PostgreSQL storage for items, blobs and config
* **db:** add the metrics store with minute, hour and lifetime rollups
* **db:** broadcast queue, history and health changes
* **db:** health check schedule and results
* **db:** keep unreferenced NZBs for a retention window and prune old history
* **db:** list recent health check results
* **db:** paged, filtered file queries for the explorer
* **db:** query id shards, completed download dirs and remove queued jobs
* **db:** record which item each finished read was of
* **db:** squash migrations into one initial schema
* **db:** store queue and history
* **db:** store the single admin login in accounts
* **health:** analyze media with ffprobe and repair broken MP4 containers
* **health:** choose the check sample size with a slider
* **health:** find the Arr that imported a STRM handoff
* **health:** report playback damage, hide replaced files and retry with 503
* **health:** share a durable per-media search limit
* **health:** show the check schedule and link checked files to the explorer
* **health:** STAT health checks with Sonarr/Radarr repair
* **health:** two-strike checks, damage classification and Arr replacement
* **import:** accept C# admin and WebDAV passwords at the first sign-in
* **import:** carry a C# install's library, history and settings over on first boot
* **import:** carry C#'s STRM setup over and keep its STRM links playing
* **import:** convert the library when the import strategy, STRM key, public URL or mount changes
* **import:** keep Arrs waiting when the upgrade from C# fails
* **import:** map C# settings onto ours in the upgrade report
* **import:** report what importing a C# /config would carry over
* **mount:** log FUSE requests and mount lifecycle
* **mount:** mount the tree read-only over FUSE with remount backoff and kernel tuning
* **mount:** name FUSE readers by process, pid and uid/gid
* **nntp:** add community-maintained provider catalog compiled from providers/*.toml
* **nntp:** add Easyusenet and more provider servers to the catalog
* **nntp:** add implicit TLS, pipelined BODY and zero-copy streaming decode
* **nntp:** add missing provider servers to the catalog
* **nntp:** add pipelined per-provider connection pool with global download permits
* **nntp:** add pipelined STAT and a keepalive warm connection floor
* **nntp:** count breaker trips and provider rescues, trace reply latency and decode
* **nntp:** count provider requests and trace segment fetches
* **nntp:** fail over across providers with per-provider circuit breakers and connection-limit throttling
* **nntp:** fetch and decode yEnc article bodies over one connection
* **nntp:** let diagnostics take a provider exclusively and yield to playback
* **nntp:** log provider outages and connection limits once as warnings
* **nntp:** meter provider downloads and skip providers whose quota is used up
* **nntp:** open connections ahead of demand with prewarm
* **nntp:** route by provider priority levels and skip missed backbones
* **nntp:** skip providers that recently lacked an article
* **par2:** read PAR2 file descriptions and slice checksums from partial files and verify slices
* **queue:** count imports and health check results since start
* **queue:** expand stored archives nested inside archives
* **queue:** fail full disc releases in video categories
* **queue:** fail releases with missing or invalid media and enforce the owning Arr's media type
* **queue:** hand jobs off as STRM files in STRM mode
* **queue:** import and stream AES-encrypted RAR and 7z members
* **queue:** import queued NZBs into /content with PAR2 names, archive members and STAT sampling
* **queue:** import two jobs at once and drop results of jobs removed mid-import
* **queue:** name obfuscated files after their release folder
* **queue:** parse NZBs with SABnzbd's acceptance rules, including gzip and namespaced files
* **queue:** pause the queue or single jobs, configure concurrency and back off retries
* **queue:** requeue imports that stall and fail them on the third stall
* **queue:** return the queued job for a duplicate NZB and record refused NZBs as failed
* **queue:** store Windows-safe file and folder names
* **sab:** add NZBs by URL with mode=addurl
* **sab:** identify as SABnzbd when fetching NZBs
* **sab:** retry failed jobs from their stored NZB
* **sab:** serve the SABnzbd API for adding NZBs, queue and history
* **sab:** tell owning Arrs about finished jobs
* **stream:** add a shared segment cache and performance settings
* **stream:** add seekable segment reader with ordered prefetch
* **stream:** bound decoded bytes in flight with a shared in-order budget
* **stream:** fill missing MPEG-TS segments with null packets
* **stream:** stop playback past too much missing data
* **stream:** trace read-ahead window, connection queueing, hedge wins and drained replies
* **ui:** add a performance settings page
* **ui:** add Network settings with trusted proxies
* **ui:** add NZBs from the queue page with a chosen category
* **ui:** add provider and settings screens
* **ui:** add provider speed test and auto-tune pipeline actions
* **ui:** add sign-in requirement to Settings &gt; Authentication
* **ui:** add sign-in, queue, history and health screens
* **ui:** add Sportarr instances, move providers under settings as NNTP Providers and settings below system
* **ui:** add the overview dashboard, Prometheus toggle and trace export
* **ui:** chip input for download client categories
* **ui:** choose between symlinks and STRM files on the Imports page
* **ui:** collapse subtitle tracks into one media line
* **ui:** confirm the admin password during first-time setup
* **ui:** download a support pack from Settings &gt; Support
* **ui:** edit extra blocked filename patterns in import settings
* **ui:** filter the Explorer by encryption and show it in file details
* **ui:** group repeated reads of a file into one playback row
* **ui:** group settings into platform, automation and system sections and rename account to authentication
* **ui:** health monitoring settings, state filters and needs-attention list
* **ui:** hide system folders in the explorer tree behind a toggle
* **ui:** in-browser player with recovery and playback diagnostics
* **ui:** library explorer with tree, filters, details and removal preview
* **ui:** link completed queue jobs to their files in the explorer
* **ui:** list overview providers in failover order
* **ui:** mute release details after the year in item names
* **ui:** pause and resume the queue and jobs, set import concurrency
* **ui:** preview and follow library conversions from the Imports page
* **ui:** provider quota settings, usage bars, usage reset and timed test progress
* **ui:** redesign the overview dashboard with activity, provider, rescue, record and catalogue panels
* **ui:** replace the logo with a simpler vector mark
* **ui:** restyle with shadcn and the logo palette
* **ui:** rework overview layout, chart controls and stat hierarchy
* **ui:** say on the health page when routine checks are off
* **ui:** serve the embedded web UI
* **ui:** show container CPU and memory on the System page
* **ui:** show each Arr's SABnzbd clients and whether they point here
* **ui:** show history below the queue and drop the history page
* **ui:** show import errors in a details dialog and quiet queue rows
* **ui:** show media analysis and broken containers in the explorer
* **ui:** show mount status and recent logs
* **ui:** show shared backbones and failover order on the providers page
* **ui:** show streaming quality, provider tail latency, workload cost and read history
* **ui:** show the segment cache budget on the memory bar
* **ui:** show trends, usage by app, rejected releases, stall counts and import durations
* **ui:** show version and live activity in the sidebar
* **ui:** show when a newer build is available on main
* **ui:** split segment cache from app memory on the System page
* **ui:** split settings into a page per category
* **ui:** test an Arr connection from Settings &gt; Arr instances
* **ui:** trace reads and show where playback stalled
* **ui:** view the C# import report again from Settings &gt; Support
* **vfs:** list open reads and trace them on demand
* **vfs:** serve /content, /.ids, /completed-symlinks and /nzbs with multipart readers
* **webdav:** serve the tree over WebDAV and /view with ranges, Basic auth and NZB drop-in
* **webdav:** show the client address in read history
* **yenc:** add incremental decode that stops at yEnc control lines and the NNTP terminator
* **yenc:** add rapidyenc-backed yEnc decode, encode and CRC32 crate


### Bug Fixes

* **api:** check for newer releases instead of newer commits on main
* **api:** count only failures the caller sees as errors
* **api:** decimal performance presets that keep at least the previous byte budgets
* **api:** group read usage by the app's first word
* **api:** load library folders saved before they gained an Arr path
* **api:** no trailing dot on links converted from STRM files for extensionless items
* **api:** read the player filter of /reads from the query string
* **api:** say the server keeps no copy of a support pack
* **api:** start with defaults instead of failing on an out-of-range stored setting
* **api:** write the support pack generated_at as an RFC 3339 time
* **arr:** reconcile only after the first discovery found each Arr's clients
* **auth:** say the username or password is wrong when sign-in fails
* **db:** delete a job folder emptied through its subfolders
* **db:** delete job folders left empty when their last file is deleted
* **db:** keep metrics stores that fail migration and quarantine corrupt ones
* **deps:** update rustls to 0.23.46 for RUSTSEC-2026-0346..0349
* **deps:** update rustls-webpki and webpki-roots for distrusted CA advisories
* **health:** keep items when an Arr reports a file missing from disk
* **health:** keep repair owner lookup working after SAB history deletion
* **health:** never replace a file while it is being watched
* **health:** one failing file no longer stops health checks for the library
* **health:** repair migrated files whose download history is gone
* **import:** accept a library folder that holds the mount or STRM directory
* **import:** bring C# health checks scheduled years out within 90 days
* **import:** carry over C# downloads with an empty category or unknown size
* **import:** carry over C# quota usage and storage-group backbones
* **mount:** date fixed directories from server start instead of 1970
* **mount:** give fixed folders a constant date instead of server start
* **mount:** keep FUSE reads in order and survive panics and kills
* **mount:** let Arr apps import links from the FUSE mount
* **mount:** measure first byte from the first read, not from open
* **mount:** warn when FUSE readahead can't be raised in Docker
* **mount:** warn when the mount is not visible outside the container
* **nntp:** a STAT success no longer resets the breaker back-off
* **nntp:** count a dropped provider connection as one failure
* **nntp:** fail over to the next provider when a stream read times out
* **nntp:** fail over when a provider serves the wrong part of a post
* **nntp:** probe a tripped provider once its cooldown ends
* **nntp:** report unavailable rather than corrupt when a provider was skipped
* **nntp:** requests that finish after a trip no longer close the breaker
* **nntp:** stop hung new connections from stalling playback
* **nntp:** stream reads give up after 30 s without a download slot
* **queue:** cap each import at 16 provider requests across all steps
* **queue:** fail over when a provider serves the wrong article during import
* **queue:** one crashing import no longer stops the queue
* **queue:** rename every file of packs that carry one PAR2 set per file
* **sab:** create category folders up front so Arr path checks pass
* **sab:** match parameter and NZB file field names case-insensitively
* **stream:** keep disk cache recency across restarts
* **stream:** stamp body progress at arrival and allow per-reader experiment switches
* **ui:** align overview tile trends and show short read times in seconds
* **ui:** allow picking NZB files on iOS
* **ui:** clarify the read-ahead hint
* **ui:** drop decimals from overview activity totals
* **ui:** fit provider settings on mobile and name slider thumbs
* **ui:** fit the player to the window and warn about undecodable audio
* **ui:** focus the username field on the sign-in page
* **ui:** format sub-millisecond first bytes and single stalls in read history
* **ui:** give settings section headers their own tier
* **ui:** indent the orphan action under auto-repair
* **ui:** mute release details in overview file names
* **ui:** open the player on plain-HTTP LAN addresses
* **ui:** pluralize held reconciliation counts
* **ui:** put Add Arr instance at the top like Add provider
* **ui:** queue page no longer crashes when the default category is empty
* **ui:** rename the providers settings link to Providers
* **ui:** scroll a new Arr instance fully into view
* **ui:** scroll dialogs that are taller than the window
* **ui:** scroll to the file details card when it opens in Explorer
* **ui:** show an error with a reload button instead of a blank page
* **ui:** show sizes, speeds and tuning in decimal MB and GB
* **ui:** show the hostname, port, TLS and backbone a provider profile sets
* **ui:** show the orphan action only while auto-repair is on
* **ui:** stop asking to convert a library that needs no changes
* **ui:** stop library conversion buttons from saving settings
* **ui:** wrap page header actions on narrow screens


### Performance Improvements

* **db:** index job folders, NZB references and latest health checks
* **db:** keep an hourly provider-bytes summary for metrics records
* **db:** look up latest health only for the explorer page
* **db:** open the metrics store in the metrics task
* **mount:** raise FUSE background limits inside containers
* **nntp:** keep two connections warm to each primary provider
* **nntp:** serve waiting playback requests before imports and health
* **nntp:** spread requests across idle connections before pipelining
* **nntp:** stream decoded body chunks and skip requests cancelled while queued
* **nntp:** wait for a connecting slot instead of queueing behind a busy connection
* **sab:** filter and page history in SQL
* **stream:** cache bodies that arrive after their reader left
* **stream:** hedge slow head segments and warn on size mismatches
* **stream:** keep the previous segment so out-of-order reads do not reset prefetch
* **stream:** keep the read-ahead open when playback keeps pace with downloads
* **stream:** open the read-ahead window fully after the first segment
* **stream:** prewarm connections when a read window starts
* **stream:** serve the awaited segment as it arrives and open bounded ranges fully
* **stream:** stream every prefetched segment in as it arrives


### Refactors

* **health:** move the Arr client into an arr crate shared by all six profiles


### Build System

* **docker:** build the web UI into the image
* **docker:** include ffprobe in the runtime image
* **docker:** move the image and release builds to Ubuntu 26.04
* **docker:** ship the server as an ubuntu:24.04 image with FUSE support
* target glibc on Ubuntu 24.04 instead of musl
