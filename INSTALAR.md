# Instalar o OpenMix

O **Studio** (`openmix`) é o aplicativo de produção de vídeo ao vivo. O **Call Server** (`openmix-call-server`) é opcional e serve a página que o convidado abre no navegador. Para usar o Studio com um servidor já hospedado, peça ao administrador o endereço HTTPS e a chave do estúdio. O convidado precisa apenas do link da chamada.

> **FFmpeg e FFprobe já vêm incluídos:** todos os instaladores nativos e pacotes portáteis oficiais trazem compilações LGPL verificadas de `ffmpeg` e `ffprobe` dentro da pasta `ffmpeg/` ao lado do executável (junto com `ffmpeg/LICENSE.txt` e os arquivos de atribuição):
> - **Windows e Linux:** FFmpeg `n8.1.3-1018-g945159fc5b` sob **LGPL v3.0** (`BtbN/FFmpeg-Builds` `autobuild-2026-11-30-12-45`).
> - **macOS Apple Silicon:** FFmpeg `8.1.2` sob **LGPL v2.1 + OpenSSL** (`serversideup/ffmpeg-lgpl-builds` `v8.1.2-27`, incluindo `FFMPEG-LICENSE.md`, `COPYING.LGPLv2.1`, `OPENSSL-LICENSE` e `SOURCE.txt`).
>
> **Você não precisa instalar o FFmpeg manualmente.** Se desejar usar outra compilação, defina `OPENMIX_FFMPEG_PATH` e `OPENMIX_FFPROBE_PATH` (ou, nos pacotes graváveis `.zip`, `.msi`, `.tar.gz`, `.deb` e `.app`, substitua os binários na pasta `ffmpeg/`).

Todos os instaladores e pacotes portáteis oficiais ficam disponíveis na [página de releases](https://github.com/Gustitolito/openmix/releases/latest).

## Windows 64 bits (x86-64)

### Instalador nativo `.msi` (recomendado)

1. Baixe `openmix-v<VERSÃO>-x86_64.msi` na [página de releases](https://github.com/Gustitolito/openmix/releases/latest).
2. Execute o instalador `.msi`. Ele instala o `openmix.exe`, o `openmix-call-server.exe`, o driver `openmix_vcam.dll` (Câmera Virtual DirectShow), a pasta `ffmpeg\` (`ffmpeg.exe`, `ffprobe.exe` e `LICENSE.txt` LGPL v3.0) e a documentação em `C:\Program Files\OpenMix`, além de criar o atalho **OpenMix Studio** no Menu Iniciar e limpar automaticamente o registro por usuário (`HKCU`) da Câmera Virtual DirectShow para a conta de usuário que executar a desinstalação.
   - Para instalação silenciosa com atalho na Área de Trabalho:
     ```powershell
     msiexec /i openmix-v<VERSÃO>-x86_64.msi /qn INSTALLDESKTOPSHORTCUT=1
     ```
3. Abra **OpenMix Studio** pelo Menu Iniciar. Com os drivers de vídeo instalados e uma GPU compatível, o Studio já reconhece automaticamente o FFmpeg/FFprobe embutido, mostra os monitores **Preview** e **Program** e permite registrar a Câmera Virtual diretamente pela interface sem `regsvr32` manual.

### Pacote portátil `.zip`

1. Baixe `openmix-v<VERSÃO>-x86_64-pc-windows-msvc.zip` da mesma release.
2. Clique com o botão direito no ZIP, escolha **Extrair tudo** e abra a pasta extraída.
3. Execute **openmix.exe** diretamente da pasta (os binários `ffmpeg\ffmpeg.exe` e `ffmpeg\ffprobe.exe` LGPL v3.0 já estão incluídos).

### `winget`

Os manifestos oficiais do Windows Package Manager (`Gustitolito.OpenMix`) e o gerador de release estão em `packaging/winget/`. Assim que a versão estiver publicada no repositório comunitário `microsoft/winget-pkgs`, você poderá instalar com:

```powershell
winget install --id Gustitolito.OpenMix --exact
```

## Linux x86-64

### Pacote Debian / Ubuntu (`.deb`)

1. Baixe `openmix_<VERSÃO>_amd64.deb` na [página de releases](https://github.com/Gustitolito/openmix/releases/latest).
2. Instale pelo `apt` para resolver automaticamente as dependências de áudio, Vulkan e portal gráfico:
   ```sh
   sudo apt update
   sudo apt install ./openmix_<VERSÃO>_amd64.deb
   ```
3. O pacote instala os binários e o FFmpeg/FFprobe LGPL v3.0 em `/opt/openmix/` (com `/opt/openmix/ffmpeg/`), cria links simbólicos `openmix` e `openmix-call-server` em `/usr/bin/` sem conflitar com um `ffmpeg` do sistema, e adiciona o atalho no menu de aplicativos, ícone vetorial e documentação em `/usr/share/doc/openmix/`.

### Pacote portátil `AppImage`

1. Baixe `openmix-v<VERSÃO>-x86_64.AppImage` (já inclui `ffmpeg` e `ffprobe` LGPL v3.0 internamente).
2. Caso a sua distribuição ainda não tenha as bibliotecas básicas de Vulkan/áudio/portal instaladas (no Ubuntu 24.04: `sudo apt install libasound2t64 libvulkan1 gstreamer1.0-tools gstreamer1.0-pipewire gstreamer1.0-plugins-base xdg-desktop-portal`), instale-as.
3. Dê permissão de execução e inicie o Studio:
   ```sh
   chmod +x openmix-v<VERSÃO>-x86_64.AppImage
   ./openmix-v<VERSÃO>-x86_64.AppImage
   ```
   Para iniciar o Call Server embutido no mesmo AppImage, passe `--call-server`. Como o AppImage é montado em modo somente leitura em tempo de execução, use `OPENMIX_FFMPEG_PATH` e `OPENMIX_FFPROBE_PATH` se quiser apontar para outra compilação do FFmpeg.

### Pacote portátil `.tar.gz`

Baixe `openmix-v<VERSÃO>-x86_64-unknown-linux-gnu.tar.gz`, extraia o arquivo e execute `./openmix` em uma sessão gráfica com drivers Vulkan (a pasta `ffmpeg/` LGPL v3.0 já acompanha o pacote). No Ubuntu 24.04, se necessário instale apenas as bibliotecas do ambiente gráfico/áudio:

```sh
sudo apt update
sudo apt install libasound2t64 libvulkan1 gstreamer1.0-tools gstreamer1.0-pipewire gstreamer1.0-plugins-base xdg-desktop-portal
./openmix
```

### Flatpak

O manifesto Flatpak (`io.github.gustitolito.OpenMix`, baseado no `org.freedesktop.Platform` 24.08 e incluindo o FFmpeg LGPL v3.0 fixado por SHA-256 em `/app/bin/ffmpeg/`) está disponível em `packaging/flatpak/io.github.gustitolito.OpenMix.yml` para empacotamento local com `flatpak-builder` e submissão ao Flathub.

> **Captura de tela no Wayland:** abra **+ Add Input → Screen / Window** e confirme a fonte no seletor do ambiente gráfico. O desktop precisa ter um backend do `xdg-desktop-portal` com suporte a ScreenCast.

## macOS Apple Silicon (M1 / M2 / M3 / M4, macOS 13+)

### Homebrew Cask (recomendado via terminal)

```sh
brew tap Gustitolito/openmix
brew install --cask openmix
```

O Cask fixa o SHA-256 do `.dmg` oficial da release (veja a nota de assinatura ad-hoc/Gatekeeper abaixo).

### Imagem de disco `.dmg` (instalação manual)

1. Baixe `openmix-v<VERSÃO>-aarch64-apple-darwin.dmg` na [página de releases](https://github.com/Gustitolito/openmix/releases/latest).
2. Abra o `.dmg` e arraste **OpenMix.app** para a pasta **Applications**. O bundle já inclui `ffmpeg` e `ffprobe` **LGPL v2.1 + OpenSSL** (`8.1.2`, junto com `LICENSE.txt`, `FFMPEG-LICENSE.md`, `COPYING.LGPLv2.1`, `OPENSSL-LICENSE` e `SOURCE.txt`) em `OpenMix.app/Contents/MacOS/ffmpeg/`, oferecendo codificação/decodificação **VideoToolbox** e **AudioToolbox**, reprodução, gravação e transmissão **RTMP/RTMPS** prontos para uso — sem precisar instalar o FFmpeg manualmente.
   - **Nota sobre transmissão `srt://` e captura `avfoundation` no macOS:** a compilação LGPL embutida não inclui `libsrt` nem o dispositivo de entrada `avfoundation`. Se você precisar de streaming `srt://` ou captura `avfoundation` no macOS, instale a fórmula **`ffmpeg-full`** via Homebrew (`brew install ffmpeg-full`, fórmula keg-only) e defina as variáveis de ambiente:
     ```sh
     export OPENMIX_FFMPEG_PATH="/opt/homebrew/opt/ffmpeg-full/bin/ffmpeg"
     export OPENMIX_FFPROBE_PATH="/opt/homebrew/opt/ffmpeg-full/bin/ffprobe"
     ```
3. **Assinatura ad-hoc e Gatekeeper:** os builds comunitários são assinados com assinatura ad-hoc (`codesign --sign -`, sem notarização paga da Apple). Na primeira abertura, se o macOS bloquear o aplicativo, remova o atributo de quarentena no Terminal:
   ```sh
   xattr -dr com.apple.quarantine /Applications/OpenMix.app
   ```
   Ou abra **Ajustes do Sistema → Privacidade e Segurança** e clique em **Abrir Mesmo Assim**.
4. Ao usar câmeras, microfones ou captura de tela pela primeira vez, conceda permissão ao **OpenMix Studio** nas caixas de diálogo do macOS (Câmera, Microfone, Gravação de Tela e Rede Local).

### Pacote portátil `.tar.gz` (CLI / Headless / Call Server)

Para execução via terminal ou servidor de chamadas no Apple Silicon, baixe `openmix-v<VERSÃO>-aarch64-apple-darwin.tar.gz`, extraia e execute `./openmix` ou `./openmix-call-server` (a pasta `ffmpeg/` LGPL v2.1 + OpenSSL já está incluída no pacote).

## Usar um FFmpeg personalizado (opcional)

Por padrão, o OpenMix sempre dá preferência aos binários LGPL embutidos na pasta `ffmpeg/` ao lado do executável. Se você quiser usar outra compilação (por exemplo, um FFmpeg instalado via `winget`, `apt` ou `brew`):

- **Em todos os formatos (incluindo `AppImage`, que é montado somente leitura em tempo de execução):** defina as variáveis de ambiente antes de abrir o Studio:
  - `OPENMIX_FFMPEG_PATH=/caminho/para/ffmpeg`
  - `OPENMIX_FFPROBE_PATH=/caminho/para/ffprobe`
- **Em instalações graváveis (`.zip`, `.msi`, `.tar.gz`, `.deb` e `.app`):** você também pode substituir diretamente os executáveis dentro da pasta `ffmpeg/`.

## Controlar o Studio pelo celular

Escolha o IP da placa do Studio conectada à rede de produção. No exemplo, o endereço é `192.168.1.20`. No PowerShell, gere um token, copie-o e inicie o Studio.

```powershell
$env:OPENMIX_API_TOKEN = [guid]::NewGuid().ToString('N')
Set-Clipboard $env:OPENMIX_API_TOKEN
.\openmix.exe --http-bind 192.168.1.20:8088
```

No celular ou tablet conectado à mesma rede, abra `http://192.168.1.20:8088/controller` com o IP do Studio. Informe o token e confira os indicadores de Preview e Program. Use HTTP apenas em uma rede de produção confiável. Para testar no próprio computador, o endereço padrão é `http://127.0.0.1:8088/controller`.

## Receber um convidado usando um servidor existente

No Studio, abra **+ Add Input → OpenMix Call**. Preencha **Call Server URL** e **Host API Key** com os dados do administrador, dê um nome à entrada e confirme. Quando aparecer **WAITING**, clique em **Copy Link** e envie esse convite ao convidado. A chave do estúdio fica com o operador.

O convidado abre o convite no navegador, permite câmera e microfone e clica em **Entrar**. Confira **LIVE** no card e selecione a entrada em Preview para ver a câmera antes de colocá-la no ar.

## Experimentar o servidor no mesmo computador

Feche o Studio antes do teste. Execute os comandos na pasta instalada ou extraída. Eles geram uma chave temporária e abrem o Studio com a mesma chave usada pelo servidor. O endereço `127.0.0.1` serve para testar o convite em um navegador **no próprio computador**.

**Windows PowerShell**

```powershell
$env:HOST_API_KEY = [guid]::NewGuid().ToString('N')
$env:OPENMIX_CALL_API_KEY = $env:HOST_API_KEY
$callServer = Start-Process .\openmix-call-server.exe -PassThru
Invoke-RestMethod http://127.0.0.1:8910/healthz
.\openmix.exe --call-server-url http://127.0.0.1:8910
```

**Linux / macOS**

```sh
export HOST_API_KEY="$(openssl rand -hex 32)"
export OPENMIX_CALL_API_KEY="$HOST_API_KEY"
./openmix-call-server &
call_server_pid=$!
curl --retry 5 --retry-connrefused --fail http://127.0.0.1:8910/healthz
./openmix --call-server-url http://127.0.0.1:8910
```

No Linux instalado via `.deb`, os binários ficam em `/opt/openmix/` (com links em `/usr/bin/`). No macOS com instalação via `.dmg`, os binários ficam dentro do bundle em `/Applications/OpenMix.app/Contents/MacOS/`.

O endereço de saúde deve responder com `"status":"ok"`. Se a primeira consulta acontecer durante a inicialização, repita-a. No Studio, siga os passos de **OpenMix Call** acima. Ao terminar, feche o Studio e encerre o servidor no mesmo terminal com `Stop-Process -Id $callServer.Id` no Windows ou `kill "$call_server_pid"` no Linux/macOS.

## Hospedar chamadas pela internet

Para receber convidados externos em um servidor próprio, prepare um domínio com HTTPS e um relay TURN para redes restritivas. O guia de hospedagem inclui Docker Compose, configuração do coturn, portas, proxy HTTPS e testes com um convidado em outra rede. Para usar o Compose, baixe também o **Source code** da mesma release e extraia-o. O Dockerfile compila a partir desse código. Comece em `deploy/openmix-call/` dentro da pasta dos fontes. [Guia de hospedagem](deploy/openmix-call/README.md)

## Conferir o download (SHA-256)

Baixe `SHA256SUMS.txt` da mesma release e compare o hash do arquivo baixado com a linha correspondente:

**Windows (PowerShell)**

```powershell
Get-FileHash -Algorithm SHA256 "openmix-v<VERSÃO>-x86_64.msi"
Get-FileHash -Algorithm SHA256 "openmix-v<VERSÃO>-x86_64-pc-windows-msvc.zip"
```

**Linux**

```sh
sha256sum -c --ignore-missing SHA256SUMS.txt
```

**macOS**

```sh
shasum -a 256 -c --ignore-missing SHA256SUMS.txt
```
