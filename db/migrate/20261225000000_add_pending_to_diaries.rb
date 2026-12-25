class AddPendingToDiaries < ActiveRecord::Migration[4.2]
  def change
    add_column :diaries, :pending, :boolean, null: false, default: false
    add_index :diaries, :pending
  end
end
