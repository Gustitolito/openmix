# Instalar o OpenMix

O **Studio** (`openmix`) é o aplicativo de produção de vídeo ao vivo. O **Call Server** (`openmix-call-server`) é opcional e serve a página que o convidado abre no navegador. Para usar o Studio com um servidor já hospedado, peça ao administrador o endereço HTTPS e a chave do estúdio. O convidado precisa apenas do link da chamada.

Todos os instaladores e pacotes portáteis oficiais ficam disponíveis na [página de releases](https://github.com/Gustitolito/openmix/releases/latest).

## Windows 64 bits (x86-64)

### Instalador nativo `.msi` (recomendado)

1. Baixe `openmix-v<VERSÃO>-x86_64.msi` na [página de releases](https://github.com/Gustitolito/openmix/releases/latest).
2. Execute o instalador `.msi`. Ele instala o `openmix.exe`, o `openmix-call-server.exe`, o driver `openmix_vcam.dll` (Câmera Virtual DirectShow) e a documentação em `C:\Program Files\OpenMix`, além de criar o atalho **OpenMix Studio** no Menu Iniciar.
   - Para instalação silenciosa com atalho na Área de Trabalho:
     ```powershell
     msiexec /i openmix-v<VERSÃO>-x86_64.msi /qn INSTALLDESKTOPSHORTCUT=1
     ```
3. Instale o FFmpeg para arquivos de mídia, gravação, transmissão e chamadas com vídeo. No PowerShell, execute:
   ```powershell
   winget install --id Gyan.FFmpeg --exact
   ```
   Abra um novo PowerShell e confirme que `ffmpeg -version` e `ffprobe -version` exibem suas versões.
4. Abra **OpenMix Studio** pelo Menu Iniciar. Com os drivers de vídeo instalados e uma GPU compatível, o Studio mostra os monitores **Preview** e **Program** e permite registrar a Câmera Virtual diretamente pela interface sem `regsvr32` manual.

### Pacote portátil `.zip`

1. Baixe `openmix-v<VERSÃO>-x86_64-pc-windows-msvc.zip` da mesma release.
2. Clique com o botão direito no ZIP, escolha **Extrair tudo** e abra a pasta extraída.
3. Instale o FFmpeg (`winget install --id Gyan.FFmpeg --exact`) e execute **openmix.exe** diretamente da pasta.

### `winget`

Os manifestos oficiais do Windows Package Manager (`Gustitolito.OpenMix`, que também declara `Gyan.FFmpeg` como dependência) e o gerador de release estão em `packaging/winget/`. Assim que a versão estiver publicada no repositório comunitário `microsoft/winget-pkgs`, você poderá instalar com:

```powershell
winget install --id Gustitolito.OpenMix --exact
```

## Linux x86-64

### Pacote Debian / Ubuntu (`.deb`)

1. Baixe `openmix_<VERSÃO>_amd64.deb` na [página de releases](https://github.com/Gustitolito/openmix/releases/latest).
2. Instale pelo `apt` para resolver automaticamente as dependências do sistema e recomendações de mídia:
   ```sh
   sudo apt update
   sudo apt install ./openmix_<VERSÃO>_amd64.deb
   ```
3. O pacote instala `openmix` e `openmix-call-server` em `/usr/bin`, o atalho no menu de aplicativos, o ícone vetorial e a documentação em `/usr/share/doc/openmix/`.

### Pacote portátil `AppImage`

1. Baixe `openmix-v<VERSÃO>-x86_64.AppImage`.
2. Instale o FFmpeg e as bibliotecas gráficas/áudio da sua distribuição (no Ubuntu 24.04: `sudo apt install ffmpeg libasound2t64 libvulkan1 gstreamer1.0-tools gstreamer1.0-pipewire gstreamer1.0-plugins-base xdg-desktop-portal`).
3. Dê permissão de execução e inicie o Studio:
   ```sh
   chmod +x openmix-v<VERSÃO>-x86_64.AppImage
   ./openmix-v<VERSÃO>-x86_64.AppImage
   ```
   Para iniciar o Call Server embutido no mesmo AppImage, passe `--call-server`.

### Pacote portátil `.tar.gz`

Baixe `openmix-v<VERSÃO>-x86_64-unknown-linux-gnu.tar.gz`, extraia o arquivo e execute em uma sessão gráfica com drivers Vulkan. No Ubuntu 24.04:

```sh
sudo apt update
sudo apt install ffmpeg libasound2t64 libvulkan1 gstreamer1.0-tools gstreamer1.0-pipewire gstreamer1.0-plugins-base xdg-desktop-portal
ffmpeg -version
ffprobe -version
./openmix
```

### Flatpak

O manifesto Flatpak (`io.github.gustitolito.OpenMix`, baseado no `org.freedesktop.Platform` 24.08) está disponível em `packaging/flatpak/io.github.gustitolito.OpenMix.yml` para empacotamento local com `flatpak-builder` e submissão ao Flathub.

> **Captura de tela no Wayland:** abra **+ Add Input → Screen / Window** e confirme a fonte no seletor do ambiente gráfico. O desktop precisa ter um backend do `xdg-desktop-portal` com suporte a ScreenCast.

## macOS Apple Silicon (M1 / M2 / M3 / M4, macOS 13+)

### Imagem de disco `.dmg` (recomendado)

1. Instale o FFmpeg via [Homebrew](https://brew.sh/) para decodificação/gravação, streaming e aceleração VideoToolbox:
   ```sh
   brew install ffmpeg
   ffmpeg -version
   ffprobe -version
   ```
2. Baixe `openmix-v<VERSÃO>-aarch64-apple-darwin.dmg` na [página de releases](https://github.com/Gustitolito/openmix/releases/latest).
3. Abra o `.dmg` e arraste **OpenMix.app** para a pasta **Applications**.
4. **Assinatura ad-hoc e Gatekeeper:** os builds comunitários são assinados com assinatura ad-hoc (`codesign --sign -`, sem notarização paga da Apple). Na primeira abertura, se o macOS bloquear o aplicativo, remova o atributo de quarentena no Terminal:
   ```sh
   xattr -dr com.apple.quarantine /Applications/OpenMix.app
   ```
   Ou abra **Ajustes do Sistema → Privacidade e Segurança** e clique em **Abrir Mesmo Assim**.
5. Ao usar câmeras, microfones ou captura de tela pela primeira vez, conceda permissão ao **OpenMix Studio** nas caixas de diálogo do macOS (Câmera, Microfone, Gravação de Tela e Rede Local).

### Pacote portátil `.tar.gz` (CLI / Headless / Call Server)

Para execução via terminal ou servidor de chamadas no Apple Silicon, baixe `openmix-v<VERSÃO>-aarch64-apple-darwin.tar.gz`, extraia e execute `./openmix` ou `./openmix-call-server`.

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

No macOS com instalação via `.dmg`, os binários ficam dentro do bundle em `/Applications/OpenMix.app/Contents/MacOS/`.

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
