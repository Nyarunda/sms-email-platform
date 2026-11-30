//! ============================================================================
//! ROLES AND PERMISSIONS
//!
//! Two separate worlds, with two separate permission types:
//!
//!   PLATFORM STAFF (people who run the business)        -> StaffPermission
//!     Owner           — everything, including managing other staff
//!     SubAdmin        — runs the business day to day; can't manage owners/sub-admins
//!     AccountManager  — looks after ONLY the companies assigned to them
//!
//!   COMPANY MEMBERS (people/software at a customer)     -> ClientPermission
//!     Owner      — everything for their company
//!     Admin      — everything except managing owners/admins
//!     Developer  — API keys + sending
//!     Billing    — balances, statements, alert settings
//!     Sender     — sends messages, sees results
//!     Viewer     — read-only
//!     API keys   — each key gets a chosen subset of permissions ("scopes")
//!
//! HOW RUST HELPS HERE (why it's hard to get wrong):
//!
//! 1. Separate types. A StaffPermission can never be checked against a company
//!    role, or the other way round — that's a compile error, not a bug in production.
//!
//! 2. Exhaustive `match` with NO `_ =>` fallback. When someone adds a new
//!    permission, the code won't compile until they decide, for EVERY role,
//!    whether it's allowed. Nothing is ever granted by accident.
//!
//! 3. Permissions in function signatures. A handler is written like:
//!    `async fn send_sms(member: Member<perm::SmsSend>, ...)`
//!    The check runs before the handler, and reviewers can see each endpoint's
//!    required permission just by reading its signature.
//!
//! ============================================================================

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Platform staff
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StaffRole {
    Owner,
    SubAdmin,
    AccountManager,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaffPermission {
    /// Create/edit staff accounts (limited further by rank, see `can_manage`).
    ManageStaff,
    /// Assign account managers to companies.
    AssignAccountManagers,
    CreateClients,
    /// See companies (account managers: only their assigned ones).
    ViewClients,
    /// Suspend/reactivate companies, change sender IDs.
    UpdateClients,
    /// Record payments and add credits.
    RecordTopUps,
    /// Add/edit users inside a company (support work).
    ManageClientUsers,
    ViewAuditLog,
    /// Platform dashboard: revenue, queue health, top companies.
    ViewPlatformStats,
    /// See provider accounts and their health (never their credentials).
    ViewProviders,
    /// Add, change, test and switch off provider accounts. Owners only:
    /// these hold the keys that send every customer's messages.
    ManageProviders,
    /// Review sender ID applications and record each network's decision
    /// (account managers: their assigned companies only).
    ReviewSenderIds,
    /// Set price tiers and negotiated prices.
    ManagePricing,
}

impl StaffRole {
    /// Does this role have this permission?
    /// Matching on the PERMISSION (not the role) with no `_` arm forces a
    /// decision for every role whenever a permission is added.
    pub const fn allows(self, permission: StaffPermission) -> bool {
        use StaffPermission as P;
        use StaffRole::*;
        match permission {
            P::ManageStaff => matches!(self, Owner | SubAdmin),
            P::AssignAccountManagers => matches!(self, Owner | SubAdmin),
            P::CreateClients => matches!(self, Owner | SubAdmin),
            P::ViewClients => matches!(self, Owner | SubAdmin | AccountManager),
            P::UpdateClients => matches!(self, Owner | SubAdmin),
            P::RecordTopUps => matches!(self, Owner | SubAdmin),
            P::ManageClientUsers => matches!(self, Owner | SubAdmin | AccountManager),
            P::ViewAuditLog => matches!(self, Owner | SubAdmin),
            P::ViewPlatformStats => matches!(self, Owner | SubAdmin),
            P::ViewProviders => matches!(self, Owner | SubAdmin),
            P::ManageProviders => matches!(self, Owner),
            P::ReviewSenderIds => matches!(self, Owner | SubAdmin | AccountManager),
            P::ManagePricing => matches!(self, Owner | SubAdmin),
        }
    }

    /// Higher number = more power.
    pub const fn rank(self) -> u8 {
        match self {
            StaffRole::Owner => 3,
            StaffRole::SubAdmin => 2,
            StaffRole::AccountManager => 1,
        }
    }

    /// You can only create, edit or deactivate staff BELOW your own rank —
    /// and only if your role may manage staff at all. (Both checks live here,
    /// so this rule is safe even if a caller forgets the permission check.)
    /// A sub-admin can never make someone an owner — or make themselves one.
    pub const fn can_manage(self, target: StaffRole) -> bool {
        self.allows(StaffPermission::ManageStaff) && self.rank() > target.rank()
    }

    /// Owners and sub-admins see every company; account managers only their own.
    pub const fn sees_all_clients(self) -> bool {
        match self {
            StaffRole::Owner | StaffRole::SubAdmin => true,
            StaffRole::AccountManager => false,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            StaffRole::Owner => "owner",
            StaffRole::SubAdmin => "sub_admin",
            StaffRole::AccountManager => "account_manager",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "owner" => Some(StaffRole::Owner),
            "sub_admin" => Some(StaffRole::SubAdmin),
            "account_manager" => Some(StaffRole::AccountManager),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Company members
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientRole {
    Owner,
    Admin,
    Developer,
    Billing,
    Sender,
    Viewer,
}

/// Permissions inside one company. The text form (e.g. "sms:send") is what
/// API-key scopes are stored as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ClientPermission {
    #[serde(rename = "account:read")]
    AccountRead,
    #[serde(rename = "account:settings")]
    AccountSettingsUpdate,
    #[serde(rename = "transactions:read")]
    TransactionsRead,
    #[serde(rename = "notifications:read")]
    NotificationsRead,
    #[serde(rename = "users:manage")]
    UsersManage,
    #[serde(rename = "api_keys:manage")]
    ApiKeysManage,
    #[serde(rename = "sms:send")]
    SmsSend,
    #[serde(rename = "email:send")]
    EmailSend,
    #[serde(rename = "batches:read")]
    BatchesRead,
    /// Buy credits with M-Pesa.
    #[serde(rename = "topups:create")]
    TopUpsCreate,
    /// Dashboards: sends, delivery rates and spend over time.
    #[serde(rename = "stats:read")]
    StatsRead,
    /// The address book: contacts and groups.
    #[serde(rename = "contacts:manage")]
    ContactsManage,
    /// Reusable message templates.
    #[serde(rename = "templates:manage")]
    TemplatesManage,
    /// Where we POST delivery events (the company's own system).
    #[serde(rename = "webhooks:manage")]
    WebhooksManage,
    /// Apply for sender IDs (with company documents) and choose the default.
    #[serde(rename = "sender_ids:manage")]
    SenderIdsManage,
    /// Add and verify the company's own email sending domains.
    #[serde(rename = "domains:manage")]
    DomainsManage,
    /// Send WhatsApp template messages (and submit templates for approval).
    #[serde(rename = "whatsapp:send")]
    WhatsappSend,
    /// Build USSD menus and surveys, and choose which menu a USSD code runs.
    #[serde(rename = "flows:manage")]
    FlowsManage,
    /// Approve or reject sends held for approval, and set the approval rule.
    #[serde(rename = "campaigns:approve")]
    CampaignsApprove,
}

impl ClientPermission {
    pub const ALL: [ClientPermission; 19] = [
        ClientPermission::AccountRead,
        ClientPermission::AccountSettingsUpdate,
        ClientPermission::TransactionsRead,
        ClientPermission::NotificationsRead,
        ClientPermission::UsersManage,
        ClientPermission::ApiKeysManage,
        ClientPermission::SmsSend,
        ClientPermission::EmailSend,
        ClientPermission::BatchesRead,
        ClientPermission::TopUpsCreate,
        ClientPermission::StatsRead,
        ClientPermission::ContactsManage,
        ClientPermission::TemplatesManage,
        ClientPermission::WebhooksManage,
        ClientPermission::SenderIdsManage,
        ClientPermission::DomainsManage,
        ClientPermission::WhatsappSend,
        ClientPermission::FlowsManage,
        ClientPermission::CampaignsApprove,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            ClientPermission::AccountRead => "account:read",
            ClientPermission::AccountSettingsUpdate => "account:settings",
            ClientPermission::TransactionsRead => "transactions:read",
            ClientPermission::NotificationsRead => "notifications:read",
            ClientPermission::UsersManage => "users:manage",
            ClientPermission::ApiKeysManage => "api_keys:manage",
            ClientPermission::SmsSend => "sms:send",
            ClientPermission::EmailSend => "email:send",
            ClientPermission::BatchesRead => "batches:read",
            ClientPermission::TopUpsCreate => "topups:create",
            ClientPermission::StatsRead => "stats:read",
            ClientPermission::ContactsManage => "contacts:manage",
            ClientPermission::TemplatesManage => "templates:manage",
            ClientPermission::WebhooksManage => "webhooks:manage",
            ClientPermission::SenderIdsManage => "sender_ids:manage",
            ClientPermission::DomainsManage => "domains:manage",
            ClientPermission::WhatsappSend => "whatsapp:send",
            ClientPermission::FlowsManage => "flows:manage",
            ClientPermission::CampaignsApprove => "campaigns:approve",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == text)
    }

    /// May an API key ever hold this permission?
    /// Keys are for software, so they can NEVER manage users or other keys.
    /// Otherwise a leaked key could create new keys and lock the owner out.
    pub const fn allowed_for_api_keys(self) -> bool {
        match self {
            ClientPermission::AccountRead
            | ClientPermission::TransactionsRead
            | ClientPermission::NotificationsRead
            | ClientPermission::SmsSend
            | ClientPermission::EmailSend
            | ClientPermission::BatchesRead
            | ClientPermission::StatsRead
            | ClientPermission::ContactsManage
            | ClientPermission::TemplatesManage
            | ClientPermission::WhatsappSend
            | ClientPermission::FlowsManage => true,
            // Spending money is for people, never for software keys.
            // Webhooks too: a leaked key must not be able to redirect every
            // delivery event (with phone numbers) to an attacker's server.
            ClientPermission::AccountSettingsUpdate
            | ClientPermission::UsersManage
            | ClientPermission::ApiKeysManage
            | ClientPermission::TopUpsCreate
            | ClientPermission::WebhooksManage
            // Applications carry the company's legal documents: people only.
            | ClientPermission::SenderIdsManage
            // A leaked key must not be able to point a domain at someone else.
            | ClientPermission::DomainsManage
            // Approval exists so a PERSON checks what goes out.
            | ClientPermission::CampaignsApprove => false,
        }
    }
}

impl ClientRole {
    pub const fn allows(self, permission: ClientPermission) -> bool {
        use ClientPermission as P;
        use ClientRole::*;
        match permission {
            P::AccountRead => true, // every member can see the basic account
            P::AccountSettingsUpdate => matches!(self, Owner | Admin | Billing),
            P::TransactionsRead => matches!(self, Owner | Admin | Billing),
            P::NotificationsRead => true,
            P::UsersManage => matches!(self, Owner | Admin),
            P::ApiKeysManage => matches!(self, Owner | Admin | Developer),
            P::SmsSend => matches!(self, Owner | Admin | Developer | Sender),
            P::EmailSend => matches!(self, Owner | Admin | Developer | Sender),
            P::BatchesRead => matches!(self, Owner | Admin | Developer | Sender | Viewer),
            P::TopUpsCreate => matches!(self, Owner | Admin | Billing),
            P::StatsRead => true, // every member can see how sending is going
            P::ContactsManage => matches!(self, Owner | Admin | Developer | Sender),
            P::TemplatesManage => matches!(self, Owner | Admin | Developer | Sender),
            P::WebhooksManage => matches!(self, Owner | Admin | Developer),
            P::SenderIdsManage => matches!(self, Owner | Admin),
            P::DomainsManage => matches!(self, Owner | Admin | Developer),
            P::WhatsappSend => matches!(self, Owner | Admin | Developer | Sender),
            P::FlowsManage => matches!(self, Owner | Admin | Developer | Sender),
            P::CampaignsApprove => matches!(self, Owner | Admin),
        }
    }

    pub const fn rank(self) -> u8 {
        match self {
            ClientRole::Owner => 4,
            ClientRole::Admin => 3,
            ClientRole::Developer | ClientRole::Billing | ClientRole::Sender => 2,
            ClientRole::Viewer => 1,
        }
    }

    /// Same rule as staff: you need `users:manage`, and you can only manage
    /// roles BELOW your own.
    pub const fn can_manage(self, target: ClientRole) -> bool {
        self.allows(ClientPermission::UsersManage) && self.rank() > target.rank()
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            ClientRole::Owner => "owner",
            ClientRole::Admin => "admin",
            ClientRole::Developer => "developer",
            ClientRole::Billing => "billing",
            ClientRole::Sender => "sender",
            ClientRole::Viewer => "viewer",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "owner" => Some(ClientRole::Owner),
            "admin" => Some(ClientRole::Admin),
            "developer" => Some(ClientRole::Developer),
            "billing" => Some(ClientRole::Billing),
            "sender" => Some(ClientRole::Sender),
            "viewer" => Some(ClientRole::Viewer),
            _ => None,
        }
    }

    /// All permissions this role has (shown by GET /v1/me so UIs can hide buttons).
    pub fn permissions(self) -> Vec<ClientPermission> {
        ClientPermission::ALL
            .into_iter()
            .filter(|p| self.allows(*p))
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Type-level permission markers
// ---------------------------------------------------------------------------
//
// To write `Member<perm::SmsSend>` we need a TYPE for each permission, not just
// an enum value. A "marker type" is an empty struct whose only job is to carry
// a constant. The macro below generates one per permission so we don't have
// to write them out by hand.

pub trait ClientPermissionMarker {
    const PERMISSION: ClientPermission;
}

pub trait StaffPermissionMarker {
    const PERMISSION: StaffPermission;
}

macro_rules! permission_markers {
    ($enum:ident, $trait:ident: $($name:ident),* $(,)?) => {
        $(
            #[doc = concat!("Marker type for `", stringify!($enum), "::", stringify!($name), "`.")]
            pub struct $name;
            impl $crate::permissions::$trait for $name {
                const PERMISSION: $crate::permissions::$enum = $crate::permissions::$enum::$name;
            }
        )*
    };
}

/// Company permissions as types: `Member<perm::SmsSend>`.
pub mod perm {
    permission_markers!(ClientPermission, ClientPermissionMarker:
        AccountRead, AccountSettingsUpdate, TransactionsRead, NotificationsRead,
        UsersManage, ApiKeysManage, SmsSend, EmailSend, BatchesRead,
        TopUpsCreate, StatsRead, ContactsManage, TemplatesManage, WebhooksManage,
        SenderIdsManage, DomainsManage, WhatsappSend, FlowsManage,
        CampaignsApprove,
    );
}

/// Staff permissions as types: `Staff<staff_perm::RecordTopUps>`.
pub mod staff_perm {
    permission_markers!(StaffPermission, StaffPermissionMarker:
        ManageStaff, AssignAccountManagers, CreateClients, ViewClients,
        UpdateClients, RecordTopUps, ManageClientUsers, ViewAuditLog,
        ViewPlatformStats, ViewProviders, ManageProviders, ReviewSenderIds,
        ManagePricing,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staff_roles() {
        use StaffPermission as P;
        assert!(StaffRole::Owner.allows(P::ManageStaff));
        assert!(StaffRole::SubAdmin.allows(P::RecordTopUps));
        assert!(!StaffRole::AccountManager.allows(P::RecordTopUps));
        assert!(!StaffRole::AccountManager.allows(P::CreateClients));
        assert!(StaffRole::AccountManager.allows(P::ViewClients));
        assert!(!StaffRole::AccountManager.allows(P::ViewAuditLog));
        assert!(StaffRole::Owner.allows(P::ManageProviders));
        assert!(!StaffRole::SubAdmin.allows(P::ManageProviders));
        assert!(StaffRole::SubAdmin.allows(P::ViewProviders));
        assert!(!StaffRole::AccountManager.allows(P::ViewProviders));
    }

    #[test]
    fn nobody_can_promote_to_their_own_level() {
        assert!(StaffRole::Owner.can_manage(StaffRole::SubAdmin));
        assert!(!StaffRole::SubAdmin.can_manage(StaffRole::SubAdmin));
        assert!(!StaffRole::SubAdmin.can_manage(StaffRole::Owner));
        assert!(StaffRole::SubAdmin.can_manage(StaffRole::AccountManager));
        assert!(!StaffRole::AccountManager.can_manage(StaffRole::AccountManager));

        assert!(ClientRole::Owner.can_manage(ClientRole::Admin));
        assert!(!ClientRole::Admin.can_manage(ClientRole::Admin));
        assert!(ClientRole::Admin.can_manage(ClientRole::Developer));
        assert!(!ClientRole::Developer.can_manage(ClientRole::Viewer));
    }

    #[test]
    fn client_roles() {
        use ClientPermission as P;
        assert!(ClientRole::Sender.allows(P::SmsSend));
        assert!(!ClientRole::Sender.allows(P::ApiKeysManage));
        assert!(!ClientRole::Viewer.allows(P::SmsSend));
        assert!(ClientRole::Viewer.allows(P::BatchesRead));
        assert!(ClientRole::Billing.allows(P::TransactionsRead));
        assert!(!ClientRole::Billing.allows(P::SmsSend));
        assert!(!ClientRole::Developer.allows(P::UsersManage));
        assert_eq!(
            ClientRole::Owner.permissions().len(),
            ClientPermission::ALL.len()
        );
    }

    #[test]
    fn api_keys_can_never_manage_access() {
        assert!(!ClientPermission::UsersManage.allowed_for_api_keys());
        assert!(!ClientPermission::ApiKeysManage.allowed_for_api_keys());
        assert!(!ClientPermission::TopUpsCreate.allowed_for_api_keys());
        assert!(!ClientPermission::WebhooksManage.allowed_for_api_keys());
        assert!(!ClientPermission::SenderIdsManage.allowed_for_api_keys());
        assert!(ClientPermission::SmsSend.allowed_for_api_keys());
    }

    #[test]
    fn text_round_trip() {
        for p in ClientPermission::ALL {
            assert_eq!(ClientPermission::parse(p.as_str()), Some(p));
        }
        for r in [
            StaffRole::Owner,
            StaffRole::SubAdmin,
            StaffRole::AccountManager,
        ] {
            assert_eq!(StaffRole::parse(r.as_str()), Some(r));
        }
        assert_eq!(ClientPermission::parse("everything"), None);
    }
}
