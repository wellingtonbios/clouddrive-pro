# Configuração do Google Cloud — credenciais OAuth do Google Drive

Guia replicável para criar as credenciais que o CloudDrive Pro usa para acessar o Google Drive. Reflete a interface **nova** do console (Google Auth Platform, 2025) — guias antigos que mencionam "Tela de permissão OAuth" estão desatualizados.

Tempo estimado: 20 minutos. Feito uma única vez por máquina/instalação — ou melhor: uma única vez, com as mesmas credenciais reutilizadas em todas as suas máquinas.

## Por que isso é necessário

Google só permite acesso à Drive API via OAuth2 com um `client_id` registrado. Cada instalação usa o projeto do próprio usuário — controle total, cota isolada, revogação independente. Detalhes na decisão arquitetural ADR-008 em `docs/architecture.md`.

## Passo a passo

### 1. Criar o projeto

1. Acesse https://console.cloud.google.com e faça login com a conta Google dona do Drive.
2. No seletor de projetos (topo), clique em **Novo projeto**.
3. Nome: `CloudDrive Pro` (livre). O **ID do projeto** precisa ser globalmente único — se `clouddrive-pro` estiver ocupado, aceite o sufixo gerado (ex.: `clouddrive-pro-518813`). O ID é imutável; anote-o.
4. Organização: deixe em branco (conta pessoal). **Criar**.

### 2. Habilitar a Drive API

Com o projeto selecionado, abra diretamente:

https://console.cloud.google.com/apis/library/drive.googleapis.com

Clique em **Ativar**.

### 3. Configurar a Auth Platform (tela de consentimento)

Abra: https://console.cloud.google.com/auth/overview/create?project=SEU-PROJECT-ID

O assistente tem 4 etapas:

1. **Informações do app** — Nome: `CloudDrive Pro`; e-mail de suporte: seu Gmail.
2. **Público** — **Externo** (obrigatório para contas Gmail pessoais; "Interno" só existe em Google Workspace).
3. **Dados de contato** — seu Gmail.
4. **Concluir** — marque a concordância com a política de dados do usuário das APIs do Google e clique em **Criar**.

### 4. Completar o branding (necessário para publicar)

Menu lateral → **Branding**. Para publicar em produção, o Google exige além do nome/e-mails:

- **Página inicial do aplicativo** — URL pública do projeto. Para este repositório: `https://github.com/<seu-usuario>/clouddrive-pro` (ou qualquer URL pública válida sua).
- **Link da Política de Privacidade** — ex.: `https://github.com/<seu-usuario>/clouddrive-pro/blob/main/PRIVACY.md`.
- **Domínios autorizados** — ⚠️ **armadilha real**: os domínios usados nos links acima precisam ser registrados aqui, senão o botão Salvar permanece desabilitado **sem nenhuma mensagem de erro explicativa**. Clique em **Adicionar domínio** e registre `github.com` (ou o domínio das suas URLs).
  - A verificação de propriedade no Search Console só é exigida para a *verificação formal* do app — que não é necessária para uso pessoal. Basta registrar o domínio.
- Termos de Serviço: opcional.

Clique em **Salvar** e confirme o aviso "As mudanças de marca foram salvas".

### 5. Adicionar o escopo do Drive

Menu lateral → **Acesso a dados** → **Adicionar ou remover escopos**.

⚠️ O escopo do Drive **não aparece na lista de seleção**. Use a caixa **"Adicionar escopos manualmente"** e cole:

```
https://www.googleapis.com/auth/drive
```

Adicione, marque-o na tabela e **Atualizar**. Recarregue a página para confirmar que persistiu.

**Por que o escopo amplo:** o CloudDrive Pro monta o Drive inteiro como disco — incluindo arquivos preexistentes. Escopos menores (`drive.file`) só enxergam arquivos que o próprio app criou. Justificativa completa no ADR-008. Como o app é de uso pessoal e não-verificado, o Google exibe o aviso "app não verificado" no primeiro login — comportamento esperado (clique em *Avançado → Acessar CloudDrive Pro*).

### 6. Publicar o app (crítico)

Menu lateral → **Público-alvo** → **Publicar app**.

Sem isso, o app fica em modo "Testando" e **os refresh tokens expiram em 7 dias** — você teria que refazer o login toda semana. Em produção, os tokens não expiram (só por revogação ou 6 meses de inatividade). O aviso sobre verificação pode ser ignorado: a verificação formal só é necessária para apps públicos com muitos usuários; o limite de 100 usuários de apps não-verificados é irrelevante para uso pessoal.

Confirme que o status muda para **"Em produção"**.

### 7. Criar as credenciais

Menu lateral → **Clientes** → **Criar cliente**:

- Tipo de aplicativo: **App para computador** (Desktop app)
- Nome: `CloudDrive Pro Desktop`
- **Criar**

Copie o **ID do cliente** (`*.apps.googleusercontent.com`) e a **chave secreta** (`GOCSPX-*`).

### 8. Configurar no CloudDrive Pro

Copie `.env.example` para `.env` na raiz do projeto e preencha:

```
GOOGLE_CLIENT_ID=xxxxx.apps.googleusercontent.com
GOOGLE_CLIENT_SECRET=GOCSPX-xxxxx
```

O `.env` é ignorado pelo git — nunca versione esses valores. O secret de app desktop é tratado pelo próprio Google como não-confidencial (apps instalados não conseguem guardar segredos de verdade — a proteção real do fluxo é o PKCE, RFC 8252), mas ainda assim não o publicamos por higiene.

## Verificação

A validação real acontece na Fase 2 do desenvolvimento: o assistente de conexão do app abre o navegador no fluxo OAuth e, após o consentimento, a conta aparece como conectada. Se o app estiver em modo "Testando", o login funciona mas expira em 7 dias — sinal de que a etapa 6 foi pulada.
