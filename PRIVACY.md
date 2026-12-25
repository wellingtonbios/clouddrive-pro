# Política de Privacidade — CloudDrive Pro

**Última atualização: 25 de dezembro de 2026**

## Resumo

O CloudDrive Pro é um aplicativo de código aberto que monta serviços de
armazenamento em nuvem (Google Drive, Microsoft OneDrive) como unidades de
disco virtuais no seu computador. **Todo o processamento acontece localmente
no seu dispositivo.** Não existe servidor central operado pelo autor, e
nenhum dado seu é coletado, transmitido ou vendido para terceiros.

## O que o aplicativo acessa

- **Arquivos da sua nuvem**: somente os arquivos e pastas dos serviços que
  você conectar (Google Drive e/ou OneDrive), e exclusivamente para executar
  as operações que você realiza no gerenciador de arquivos do seu sistema
  (listar, ler, criar, editar, mover, excluir — conforme suas ações).
- **Informações básicas da conta**: nome e e-mail exibidos pelo provedor de
  identidade durante a autorização, usados apenas para identificar a conta
  na interface do aplicativo.

## Onde os dados ficam

- **Tokens de acesso OAuth**: armazenados exclusivamente no cofre de
  credenciais do seu sistema operacional (Windows Credential Manager ou
  Secret Service do Linux). Nunca em texto simples, nunca em banco de dados,
  nunca transmitidos para qualquer destino além do próprio provedor da nuvem.
- **Cache local**: cópias temporárias de arquivos para desempenho, cifradas
  com AES-256-GCM no seu próprio disco. A chave de cifragem também vive no
  cofre do sistema operacional.
- **Configurações e metadados**: banco SQLite local no seu perfil de usuário.

## Comunicação de rede

O aplicativo se comunica diretamente e somente com:

- `googleapis.com` / `google.com` — autenticação e API do Google Drive
- `microsoftonline.com` / `graph.microsoft.com` — autenticação e Microsoft Graph

Toda comunicação usa HTTPS/TLS. **Nenhum dado passa por servidores do autor
ou de terceiros.** Não há telemetria, analytics, rastreamento ou publicidade.

## Compartilhamento com terceiros

Nenhum. Como não há coleta, não há o que compartilhar. O Google e a Microsoft
tratam seus dados conforme as próprias políticas de privacidade, pois são eles
os provedores do armazenamento que você escolheu usar.

## Revogação

Você pode revogar o acesso do aplicativo a qualquer momento, sem depender do
aplicativo:

- Google: https://myaccount.google.com/permissions
- Microsoft: https://account.live.com/consent/Manage

A revogação interrompe imediatamente o acesso à nuvem; os dados locais (cache
e configurações) podem ser apagados simplesmente excluindo a pasta de dados do
aplicativo no seu perfil.

## Código aberto

O código-fonte completo é público neste repositório sob licença MIT — todas as
afirmações desta política são verificáveis diretamente no código.

## Contato

Este é um projeto pessoal de código aberto. Para questões sobre privacidade,
abra uma issue neste repositório.

---

# Privacy Policy — CloudDrive Pro (English summary)

CloudDrive Pro is open-source software that mounts cloud storage as virtual
drives. **All processing happens locally on your device.** There is no central
server, no telemetry, no data collection, and no sharing with third parties.
OAuth tokens live exclusively in your operating system's credential vault;
the local cache is encrypted with AES-256-GCM; network traffic goes directly
and only to Google/Microsoft APIs over TLS. You can revoke access at any time
through your Google/Microsoft account settings. The full source code is
public under the MIT license, so every claim in this policy is verifiable.
