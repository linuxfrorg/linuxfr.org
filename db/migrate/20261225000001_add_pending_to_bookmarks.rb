class AddPendingToBookmarks < ActiveRecord::Migration[4.2]
  def change
    add_column :bookmarks, :pending, :boolean, null: false, default: false
    add_index :bookmarks, :pending
  end
end
