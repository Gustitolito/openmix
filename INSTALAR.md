# Instalar o OpenMix

O **Studio** é o aplicativo de produção de vídeo. O **Call Server** é opcional e serve a página que o convidado abre no navegador. Para usar o Studio com um servidor já hospedado, peça ao administrador o endereço HTTPS e a chave do estúdio. O convidado precisa apenas do link da chamada.

## Windows 64 bits

1. Na [página de releases](https://github.com/Gustitolito/openmix/releases/latest), baixe o ZIP para Windows x86-64. O pacote contém o Studio, o servidor e este guia.
2. Clique com o botão direito no ZIP, escolha **Extrair tudo** e abra a pasta extraída. O aplicativo é portátil.
3. Instale o FFmpeg para usar arquivos de mídia, gravação, transmissão e chamadas com vídeo. No PowerShell, execute `winget install --id Gyan.FFmpeg --exact`. Abra um novo PowerShell e confirme que `ffmpeg -version` e `ffprobe -version` exibem suas versões.
4. Abra **openmix.exe**. Com os drivers de vídeo instalados e uma GPU compatível, o Studio mostra os monitores **Preview** e **Program**. Para produção local, você já pode adicionar entradas.

## Linux x86-64

Baixe o `.tar.gz` da mesma release. Use o gerenciador de arquivos para extraí-lo. Em uma sessão gráfica com drivers Vulkan, abra um terminal na pasta que contém os executáveis. No Ubuntu 24.04, instale as dependências de mídia e execute o Studio.

```sh
sudo apt update
sudo apt install ffmpeg libasound2t64 libvulkan1 gstreamer1.0-tools gstreamer1.0-pipewire gstreamer1.0-plugins-base xdg-desktop-portal
ffmpeg -version
ffprobe -version
./openmix
```

Para compartilhar a tela ou uma janela no Wayland, abra **+ Add Input → Screen / Window** e confirme a fonte no seletor do ambiente gráfico. O desktop precisa ter um backend do portal com suporte a ScreenCast.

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

Feche o Studio antes do teste. Execute os comandos na pasta extraída. Eles geram uma chave temporária e abrem o Studio com a mesma chave usada pelo servidor. O endereço `127.0.0.1` serve para testar o convite em um navegador **no próprio computador**.

**Windows PowerShell**

```powershell
$env:HOST_API_KEY = [guid]::NewGuid().ToString('N')
$env:OPENMIX_CALL_API_KEY = $env:HOST_API_KEY
$callServer = Start-Process .\openmix-call-server.exe -PassThru
Invoke-RestMethod http://127.0.0.1:8910/healthz
.\openmix.exe --call-server-url http://127.0.0.1:8910
```

**Linux**

```sh
export HOST_API_KEY="$(openssl rand -hex 32)"
export OPENMIX_CALL_API_KEY="$HOST_API_KEY"
./openmix-call-server &
call_server_pid=$!
curl --retry 5 --retry-connrefused --fail http://127.0.0.1:8910/healthz
./openmix --call-server-url http://127.0.0.1:8910
```

O endereço de saúde deve responder com `"status":"ok"`. Se a primeira consulta acontecer durante a inicialização, repita-a. No Studio, siga os passos de **OpenMix Call** acima. Ao terminar, feche o Studio e encerre o servidor no mesmo terminal com `Stop-Process -Id $callServer.Id` no Windows ou `kill "$call_server_pid"` no Linux.

## Hospedar chamadas pela internet

Para receber convidados externos em um servidor próprio, prepare um domínio com HTTPS e um relay TURN para redes restritivas. O guia de hospedagem inclui Docker Compose, configuração do coturn, portas, proxy HTTPS e testes com um convidado em outra rede. Para usar o Compose, baixe também o **Source code** da mesma release e extraia-o. O Dockerfile compila a partir desse código. Comece em `deploy/openmix-call/` dentro da pasta dos fontes. [Guia de hospedagem](deploy/openmix-call/README.md)

## Conferir o download

Baixe `SHA256SUMS.txt` da mesma release. Compare a linha que contém o nome exato do arquivo com o resultado de `Get-FileHash -Algorithm SHA256 "openmix-v0.3.0-x86_64-pc-windows-msvc.zip"` no PowerShell ou `sha256sum "openmix-v0.3.0-x86_64-unknown-linux-gnu.tar.gz"` no Linux.
