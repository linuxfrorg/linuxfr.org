# encoding: utf-8
# == Schema Information
#
# Table name: bookmarks
#
#  id          :integer          not null, primary key
#  title       :string(160)      not null
#  cached_slug :string(165)      not null
#  owner_id    :integer
#  link        :string(2047)      not null
#  lang        :string(2)        not null
#  created_at  :datetime
#  updated_at  :datetime
#

# The users can post on theirs bookmarks.
# They can be used for sharing interesting,
# stuff found on other websites.
#
class Bookmark < Content
  self.table_name = "bookmarks"
  self.type = "Lien"

  belongs_to :owner, class_name: 'User'

  validates :title,     presence: { message: "Le titre est obligatoire" },
                        length: { maximum: 160, message: "Le titre est trop long" },
                        uniqueness: { message: "Un lien avec le même titre a déjà été proposé" }
  validates :link, presence: { message: "Vous ne pouvez pas poster un lien vide" },
                   uri: { protocols: ["http", "https"], message: "Le lien n'est pas valide" },
                   length: { maximum: 2047, message: "Le lien est trop long" },
                   uniqueness: { message: "Cette adresse de lien a déjà été proposée" }
  validates :lang, inclusion: { in: Lang.valid_codes, allow_nil: false, message: "La langue du lien doit être définie" }

  before_validation do |bookmark|
    bookmark.link = UriValidator.before_validation(bookmark.link);
  end

  after_validation do |bookmark|
    bookmark.link = UriValidator.after_validation(bookmark.link);
  end

  before_create :hold_for_newcomer
  after_commit  :notify_pending, on: :create, if: :pending?

  def title=(raw)
    raw.strip!
    write_attribute :title, raw
  end

  def create_node(attrs={})
    attrs[:cc_licensed] = false
    attrs[:public] = false if pending?
    super
  end

  def label_for_expand
    "Discuter"
  end

  def alternative_formats
    false
  end

### Modération ###

  def hold_for_newcomer
    self.pending = !owner.contributor?
    true
  end

  def approve!
    return unless pending?
    transaction do
      update_column(:pending, false)
      node.make_visible
    end
  end

  def mark_as_deleted
    update_column(:pending, false) if pending?
    super
  end

  def notify_pending
    Board.amr_notification("Le lien #{MY_PUBLIC_URL}/users/#{owner.to_param}/liens/#{to_param} attend une validation")
  end

### SEO ###

  extend FriendlyId
  friendly_id

  def should_generate_new_friendly_id?
    title_changed?
  end

### ACL ###

  def creatable_by?(account)
    account.karma > 0
  end

  def updatable_by?(account)
    account.moderator? || account.admin?
  end

  def destroyable_by?(account)
    account.moderator? || account.admin?
  end

  def viewable_by?(account)
    super || (pending? && account && (account.amr? || account.user_id == owner_id))
  end

  def commentable_by?(account)
    !pending? && super
  end

end
