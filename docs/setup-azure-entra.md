# Configuração do Microsoft Entra — credenciais OAuth do OneDrive

Guia replicável para registrar o aplicativo que o CloudDrive Pro usa para acessar o OneDrive via Microsoft Graph. Baseado no processo real executado em dezembro/2025 — o portal pode variar sutilmente.

Tempo estimado: 15 minutos. Feito uma única vez; as mesmas credenciais servem para todas as suas máquinas.

## Por que isso é necessário

O Microsoft Graph só aceita conexões OAuth2 de aplicativos registrados. Diferente do Google, apps desktop na Microsoft são **clientes públicos**: não existe `client_secret` — só o `client_id` (a proteção do fluxo é o PKCE, RFC 8252).

## Particularidade das contas pessoais (MSA)

Se a sua conta Microsoft é pessoal (outlook.com, hotmail, live.com): o Graph **não permite** criar registros de aplicativo via API com tokens de conta pessoal — o caminho suportado é o **portal do Azure**, que automaticamente provisiona um diretório para a sua conta (`<seuusuario>.onmicrosoft.com`) na primeira vez que você entra. É dentro dele que o registro vive, mesmo que você só use o OneDrive pessoal. Nada disso tem custo.

## Passo a passo

### 1. Entrar no portal

Acesse https://portal.azure.com e entre com a conta Microsoft dona do OneDrive. Se aparecer uma tela pedindo e-mail mesmo com a conta logada em outros serviços Microsoft, digite o e-mail — o SSO completa sem senha na sequência.

### 2. Criar o registro

1. Busque por **"Registros de aplicativo"** (App registrations) na barra de pesquisa do portal, ou navegue direto: `Página inicial → Microsoft Entra ID → Registros de aplicativo`.
2. **Novo registro**:
   - **Nome**: `CloudDrive Pro`
   - **Tipos de conta com suporte**: selecione **"Contas em qualquer diretório organizacional e contas pessoais da Microsoft"** (na interface nova: "Qualquer Locatário de ID de Entra + Contas Pessoais da Microsoft"). Sem isso, contas pessoais de OneDrive não conseguem entrar.
   - **URI de redirecionamento**: deixe em branco (configuramos na etapa 3 de forma mais confiável).
3. **Registrar**. Na página de visão geral, copie o **ID do aplicativo (cliente)** — um GUID como `d8162ce5-....`. Guarde-o.

### 3. Configurar o redirect de cliente público

Menu lateral do app → **Autenticação** (ou "Authentication (Preview)"):

1. **Adicionar URI de redirecionamento** / **Adicionar uma plataforma**
2. Escolha **"Aplicativos móveis e de área de trabalho"** (Mobile and desktop applications)
3. No campo de URI customizado, digite exatamente: `http://localhost`
4. **Configurar**

O Entra trata `http://localhost` de forma especial para clientes públicos: **qualquer porta** é aceita — é o que permite o fluxo loopback RFC 8252 com porta efêmera que o CloudDrive Pro usa.

### 4. Adicionar as permissões delegadas

Menu lateral → **Permissões de APIs** → **Adicionar uma permissão** → **Microsoft Graph** → **Permissões delegadas**:

| Permissão | Para quê |
|---|---|
| `Files.ReadWrite.All` | Ler/gravar todos os arquivos que o usuário acessa (inclui itens compartilhados) |
| `offline_access` | Refresh tokens — sem isso o login expira em ~1h |
| `User.Read` | Perfil básico para exibir o nome da conta (já vem por padrão) |

Marque cada uma na lista e clique em **Adicionar permissões**. Nenhuma exige consentimento de administrador — cada usuário consente por si no primeiro login.

**Dica se a lista de permissões não cooperar**: o menu **Manifesto** abre o JSON cru do registro. As permissões ficam em `requiredResourceAccess` — o `resourceAppId` do Graph é sempre `00000003-0000-0000-c000-000000000000` e os IDs universais de escopo delegado são:

```
User.Read            e1fe6dd8-ba31-4d61-89e7-88639da4683d
Files.ReadWrite.All  863451e7-0667-486c-a5d6-d135439485f0
offline_access       7427e0e9-2fba-42fe-b0c0-848c9e6a8182
```

(confira sempre contra a referência oficial de permissões do Graph — os IDs são constantes globais, mas a documentação é a fonte da verdade.)

### 5. Configurar no CloudDrive Pro

No `.env` da raiz do projeto (nunca versionado):

```
AZURE_CLIENT_ID=<GUID do ID do aplicativo>
```

Não há secret — se algum tutorial mandar criar "certificado ou segredo", ignore: segredos em apps desktop não são segredos, e a Microsoft orienta cliente público para este cenário.

## Notas operacionais

- **Aviso de editor não verificado**: apps multilocatário sem editor verificado mostram um aviso na tela de consentimento. Para uso pessoal é inofensivo — você clica em continuar uma vez por conta.
- **Refresh tokens**: com `offline_access`, duram 90 dias de desuso na plataforma Microsoft (renovam a cada uso — na prática, indefinidos para um app em uso contínuo).
- **Revogação**: em https://account.live.com/consent/Manage você vê e revoga o acesso a qualquer momento.
